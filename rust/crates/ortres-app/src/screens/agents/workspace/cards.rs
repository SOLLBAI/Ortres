//! The cards on a team's board (`taskCards.ts`, `teamTaskBoard.ts`). Every task handed to a
//! member has a card number, and a retry or a take-over keeps it.

use std::collections::{BTreeMap, HashMap, HashSet};

use ortres_shared::team_work::{CardTask, card_reference};
use serde_json::{Value, json};

use super::document::{agent, flag, group, list, list_mut, some_text, text};

pub fn card_number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

pub fn is_waiting_in_queue(task: &Value) -> bool {
    task.get("queue").is_some() && text(task, "status") == "queued"
}

/// `taskGroupId`: its member's team, or the queue's while nobody has taken it.
pub fn task_group<'a>(doc: &'a Value, task: &'a Value) -> Option<&'a str> {
    task.get("queue")
        .and_then(|queue| some_text(queue, "groupId"))
        .or_else(|| some_text(agent(doc, text(task, "agentId"))?, "groupId"))
}

struct Work<'a>(&'a Value);

impl CardTask for Work<'_> {
    fn title(&self) -> &str {
        text(self.0, "title")
    }
    fn agent_id(&self) -> &str {
        text(self.0, "agentId")
    }
    fn assigned_by(&self) -> Option<&str> {
        self.0.get("assignedBy").and_then(Value::as_str)
    }
    fn takeover(&self) -> bool {
        flag(self.0, "takeover")
    }
}

/// `cardWork`: the tasks that decide where a card stands.
fn card_work<'a>(tasks: &[&'a Value]) -> Vec<&'a Value> {
    let work: Vec<Work> = tasks.iter().map(|task| Work(task)).collect();
    ortres_shared::team_work::card_work(&work.iter().collect::<Vec<_>>())
        .into_iter()
        .map(|work| work.0)
        .collect()
}

/// `cardHolders`: the tasks that say who has a card.
pub fn card_holders<'a>(tasks: &[&'a Value], manager: Option<&str>) -> Vec<&'a Value> {
    let work: Vec<Work> = tasks.iter().map(|task| Work(task)).collect();
    ortres_shared::team_work::card_holders(&work.iter().collect::<Vec<_>>(), manager)
        .into_iter()
        .map(|work| work.0)
        .collect()
}

/// `cardText`: a card's own words, without the `card #N:` it was handed with.
pub fn card_text(task: &Value) -> &str {
    let title = task
        .get("cardText")
        .and_then(Value::as_str)
        .unwrap_or_else(|| text(task, "title"))
        .trim();
    strip_card_prefix(title).unwrap_or(title)
}

fn strip_card_prefix(title: &str) -> Option<&str> {
    let word = title.get(..4)?;
    let rest = title
        .get(4..)
        .filter(|_| word.eq_ignore_ascii_case("card"))?;
    let rest = rest.trim_start().strip_prefix('#')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let rest = rest.get(digits..).filter(|_| digits > 0)?.trim_start();
    Some(rest.strip_prefix(':').unwrap_or(rest).trim())
}

/// `withTaskCards`: numbers every team task that has none. Numbers are never used again.
pub fn number_cards(doc: &mut Value) {
    let unnumbered = |doc: &Value, task: &Value| {
        card_number(task, "card").is_none() && task_group(doc, task).is_some()
    };
    if !list(doc, "tasks").iter().any(|task| unnumbered(doc, task)) {
        return;
    }
    let mut numbering = Numbering::new(doc);
    let count = list(doc, "tasks").len();
    for index in 0..count {
        numbering.number(doc, index, &mut HashSet::new());
    }
    let Numbering {
        last,
        cards,
        numbered,
        ..
    } = numbering;
    for (task, card) in list_mut(doc, "tasks").into_iter().flatten().zip(numbered) {
        let Some((card, parent)) = card else { continue };
        if card_number(task, "card").is_none() {
            task["card"] = json!(card);
            if let Some(parent) = parent.filter(|parent| *parent != card) {
                task["cardParent"] = json!(parent);
            }
        }
    }
    doc["cards"] = Value::Array(cards);
    for group in list_mut(doc, "groups").into_iter().flatten() {
        if let Some(count) = last.get(text(group, "id")) {
            group["cardCount"] = json!(count);
        }
    }
}

/// A task's card and the card that one is part of.
type Place = (u64, Option<u64>);

struct Numbering {
    last: HashMap<String, u64>,
    existing: HashSet<(String, u64)>,
    index: HashMap<String, usize>,
    cards: Vec<Value>,
    numbered: Vec<Option<Place>>,
}

impl Numbering {
    fn new(doc: &Value) -> Self {
        let tasks = list(doc, "tasks");
        let mut this = Self {
            last: HashMap::new(),
            existing: HashSet::new(),
            index: tasks
                .iter()
                .enumerate()
                .map(|(index, task)| (text(task, "id").to_owned(), index))
                .collect(),
            cards: list(doc, "cards").to_vec(),
            numbered: vec![None; tasks.len()],
        };
        for group in list(doc, "groups") {
            if let Some(count) = card_number(group, "cardCount") {
                this.see(text(group, "id"), count);
            }
        }
        let own = list(doc, "cards")
            .iter()
            .filter_map(|card| Some((text(card, "groupId"), card_number(card, "number")?)));
        let taken = tasks
            .iter()
            .filter_map(|task| Some((task_group(doc, task)?, card_number(task, "card")?)));
        for (group, card) in own.chain(taken) {
            this.see(group, card);
            this.existing.insert((group.to_owned(), card));
        }
        this
    }

    fn see(&mut self, group: &str, card: u64) {
        let last = self.last.entry(group.to_owned()).or_default();
        *last = (*last).max(card);
    }

    fn next(&mut self, group: &str) -> u64 {
        let last = self.last.entry(group.to_owned()).or_default();
        *last += 1;
        *last
    }

    fn card_of(
        &mut self,
        doc: &Value,
        id: Option<&str>,
        trail: &mut HashSet<usize>,
    ) -> Option<u64> {
        let index = *self.index.get(id?)?;
        self.number(doc, index, trail).map(|(card, _)| card)
    }

    fn number(&mut self, doc: &Value, index: usize, trail: &mut HashSet<usize>) -> Option<Place> {
        if let Some(place) = self.numbered[index] {
            return Some(place);
        }
        let task = &list(doc, "tasks")[index];
        if let Some(card) = card_number(task, "card") {
            let place = (card, card_number(task, "cardParent"));
            self.numbered[index] = Some(place);
            return Some(place);
        }
        let group = task_group(doc, task)?;
        if !trail.insert(index) {
            return None;
        }
        let handed_on_from = self.card_of(doc, some_text(task, "parentTaskId"), trail);
        let parent = match task.get("cardBatch") {
            Some(batch) => Some(self.batch_card(group, batch, handed_on_from)),
            None => handed_on_from,
        };
        let taken_over = self.card_of(doc, some_text(task, "supersedes"), trail);
        let named = card_reference(text(task, "title"))
            .filter(|card| self.existing.contains(&(group.to_owned(), *card)));
        let card = taken_over.or(named).unwrap_or_else(|| self.next(group));
        self.existing.insert((group.to_owned(), card));
        trail.remove(&index);
        self.numbered[index] = Some((card, parent));
        self.numbered[index]
    }

    fn batch_card(&mut self, group: &str, batch: &Value, parent: Option<u64>) -> u64 {
        let key = text(batch, "key");
        let known = self.cards.iter().find(|card| text(card, "key") == key);
        if let Some(number) = known.and_then(|card| card_number(card, "number")) {
            return number;
        }
        let number = self.next(group);
        let mut card = json!({
            "number": number,
            "groupId": group,
            "title": text(batch, "title"),
            "key": key,
        });
        if let Some(parent) = parent {
            card["parent"] = json!(parent);
        }
        self.cards.push(card);
        number
    }
}

/// `boardTasks`: one task per card, without the user's own requests and the ones taken over.
pub fn board_tasks<'a>(tasks: &[&'a Value]) -> Vec<&'a Value> {
    let handed: Vec<&Value> = tasks
        .iter()
        .copied()
        .filter(|task| task.get("assignedBy").is_some())
        .collect();
    let taken_over: HashSet<&str> = handed
        .iter()
        .filter_map(|task| some_text(task, "supersedes"))
        .collect();
    let latest: Vec<&Value> = handed
        .into_iter()
        .filter(|task| !taken_over.contains(text(task, "id")))
        .collect();
    // The list's order says nothing about age: a waiting card stands where its queue puts it.
    let age = |task: &Value| {
        let open = matches!(text(task, "status"), "running" | "queued");
        (open, text(task, "startedAt").to_owned())
    };
    let mut newest: HashMap<u64, &Value> = HashMap::new();
    for &task in &latest {
        let Some(card) = card_number(task, "card") else {
            continue;
        };
        let held = newest.entry(card).or_insert(task);
        if age(task) >= age(held) {
            *held = task;
        }
    }
    latest
        .into_iter()
        .filter(|task| {
            card_number(task, "card")
                .and_then(|card| newest.get(&card))
                .is_none_or(|newest| text(newest, "id") == text(task, "id"))
        })
        .collect()
}

/// The tasks of a team's members.
pub fn team_tasks<'a>(doc: &'a Value, group_id: &str) -> Vec<&'a Value> {
    list(doc, "tasks")
        .iter()
        .filter(|task| {
            agent(doc, text(task, "agentId"))
                .is_some_and(|agent| some_text(agent, "groupId") == Some(group_id))
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Todo,
    Working,
    Checking,
    NeedsYou,
    Done,
}

impl Stage {
    pub const ALL: [Self; 5] = [
        Self::Todo,
        Self::Working,
        Self::Checking,
        Self::NeedsYou,
        Self::Done,
    ];
    /// A parent card stands where its least finished child does.
    const LEAST_FINISHED: [Self; 5] = [
        Self::NeedsYou,
        Self::Checking,
        Self::Working,
        Self::Todo,
        Self::Done,
    ];
}

pub struct BoardCard<'a> {
    pub number: u64,
    pub title: &'a str,
    pub stage: Stage,
    /// The newest task on the card; `None` for a parent card that is no task itself.
    pub task: Option<&'a Value>,
    /// Who checks the work while the card is in Checking.
    pub reviewer: Option<&'a str>,
    pub parent: Option<u64>,
    pub children: Vec<u64>,
}

/// `restsInWorking`: stopped, but not for the user.
pub fn rests_in_working(task: &Value) -> bool {
    text(task, "status") == "stopped"
        && !flag(task, "returned")
        && (flag(task, "cancelled")
            || task
                .get("unfinished")
                .is_some_and(|unfinished| text(unfinished, "kind") == "working"))
}

/// `taskCardStage`, from the tasks on the card, oldest first.
fn stage_of<'a>(tasks: &[&'a Value]) -> (Stage, Option<&'a str>) {
    let open = tasks
        .iter()
        .rposition(|task| matches!(text(task, "status"), "running" | "queued"));
    let Some(open) = open else {
        let stage = match tasks.last() {
            Some(last) if text(last, "status") == "completed" => Stage::Done,
            Some(last) if flag(last, "returned") => Stage::Todo,
            Some(last) if rests_in_working(last) => Stage::Working,
            _ => Stage::NeedsYou,
        };
        return (stage, None);
    };
    let (earlier, open) = (&tasks[..open], tasks[open]);
    if is_waiting_in_queue(open) {
        return (Stage::Todo, None);
    }
    let member = text(open, "agentId");
    let review = open
        .get("assignedBy")
        .and_then(Value::as_str)
        .is_some_and(|by| {
            earlier
                .iter()
                .any(|task| text(task, "agentId") == by && text(task, "status") == "completed")
        })
        && !earlier.iter().any(|task| text(task, "agentId") == member);
    if review {
        (Stage::Checking, Some(member))
    } else {
        (Stage::Working, None)
    }
}

/// Whether the team still deals with work whose run failed, so its card does not wait for the user:
/// its manager works and may decide without asking.
pub fn is_looked_after(doc: &Value, group_id: &str, task: &Value) -> bool {
    let requests = || {
        list(doc, "groupRequests")
            .iter()
            .filter(|request| text(request, "groupId") == group_id)
    };
    let Some(group) = group(doc, group_id) else {
        return false;
    };
    let manager = some_text(group, "deputyId");
    let failed = requests()
        .rfind(|request| some_text(request, "handoffTaskId") == Some(text(task, "id")))
        .is_some_and(|request| text(request, "status") == "failed");
    failed
        && some_text(group, "decidePolicy") != Some("ask")
        && group.get("takeOverStopped") != Some(&Value::Bool(false))
        && requests().any(|request| {
            Some(text(request, "agentId")) == manager
                && text(request, "status") == "running"
                && request.get("interrupted").is_none()
                && !flag(request, "stopRequested")
        })
}

/// `boardCards`
pub fn board_cards<'a>(doc: &'a Value, group_id: &str) -> BTreeMap<u64, BoardCard<'a>> {
    let mut on_card: BTreeMap<u64, Vec<&Value>> = BTreeMap::new();
    for task in list(doc, "tasks") {
        if let Some(card) = card_number(task, "card")
            && task_group(doc, task) == Some(group_id)
        {
            on_card.entry(card).or_default().push(task);
        }
    }
    let mut children: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut add_child = |parent: Option<u64>, child: u64| {
        if let Some(parent) = parent.filter(|parent| *parent != child) {
            let list = children.entry(parent).or_default();
            if !list.contains(&child) {
                list.push(child);
            }
        }
    };
    for (number, tasks) in &mut on_card {
        tasks.sort_by_key(|task| text(task, "startedAt"));
        *tasks = card_work(tasks);
        add_child(
            tasks
                .first()
                .and_then(|task| card_number(task, "cardParent")),
            *number,
        );
    }
    let parents: Vec<&Value> = list(doc, "cards")
        .iter()
        .filter(|card| text(card, "groupId") == group_id)
        .collect();
    for card in &parents {
        if let Some(number) = card_number(card, "number") {
            add_child(card_number(card, "parent"), number);
        }
    }
    let mut cards = BTreeMap::new();
    for (number, tasks) in &on_card {
        let Some(first) = tasks.first() else { continue };
        let (mut stage, reviewer) = stage_of(tasks);
        if stage == Stage::NeedsYou
            && tasks
                .last()
                .is_some_and(|task| is_looked_after(doc, group_id, task))
        {
            stage = Stage::Working;
        }
        cards.insert(
            *number,
            BoardCard {
                number: *number,
                title: card_text(first),
                stage,
                task: tasks.last().copied(),
                reviewer,
                parent: card_number(first, "cardParent"),
                children: children.get(number).cloned().unwrap_or_default(),
            },
        );
    }
    for card in parents {
        let Some(number) = card_number(card, "number") else {
            continue;
        };
        let children = children.get(&number).cloned().unwrap_or_default();
        let stages: Vec<Stage> = children
            .iter()
            .filter_map(|child| cards.get(child).map(|card: &BoardCard| card.stage))
            .collect();
        let stage = Stage::LEAST_FINISHED
            .into_iter()
            .find(|stage| stages.contains(stage))
            .unwrap_or(Stage::Todo);
        cards.insert(
            number,
            BoardCard {
                number,
                title: text(card, "title"),
                stage,
                task: None,
                reviewer: None,
                parent: card_number(card, "parent"),
                children,
            },
        );
    }
    cards
}
