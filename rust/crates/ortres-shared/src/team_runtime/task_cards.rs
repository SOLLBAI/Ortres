//! The board cards of a team's tasks (`taskCards.ts`).

use std::collections::{BTreeMap, HashMap, HashSet};

use super::state::{Card, State, Task};
use super::task_queue::work_so_far_text;
use crate::js_text::{is_js_space, js_trim};
use crate::team_work::{self, CardTask, card_reference, primary_issue_reference};

impl CardTask for Task {
    fn title(&self) -> &str {
        &self.title
    }
    fn agent_id(&self) -> &str {
        &self.agent_id
    }
    fn assigned_by(&self) -> Option<&str> {
        self.assigned_by.as_deref()
    }
    fn takeover(&self) -> bool {
        self.takeover
    }
}

/// `taskGroupId`: its member's team, or the queue's while nobody has taken it.
fn task_group<'a>(state: &'a State, task: &'a Task) -> Option<&'a str> {
    task.queue_group()
        .or_else(|| state.agent(&task.agent_id)?.group_id.as_deref())
}

/// `withTaskCards`: gives every team task without one a card number that is never used again. A
/// retry or a take-over keeps its card; work naming `card #N` joins that card.
pub fn number_cards(state: &mut State) {
    if state
        .tasks
        .iter()
        .all(|task| task.card.is_some() || task_group(state, task).is_none())
    {
        return;
    }
    let mut numbering = Numbering::new(state);
    for index in 0..state.tasks.len() {
        numbering.number(state, index, &mut HashSet::new());
    }
    let Numbering {
        last,
        cards,
        numbered,
        ..
    } = numbering;
    for (task, place) in state.tasks.iter_mut().zip(numbered) {
        if let Some((card, parent)) = place
            && task.card.is_none()
        {
            task.card = Some(card);
            if let Some(parent) = parent.filter(|parent| *parent != card) {
                task.card_parent = Some(parent);
            }
        }
    }
    state.cards = cards;
    for group in &mut state.groups {
        if let Some(count) = last.get(&group.id) {
            group.card_count = Some(*count);
        }
    }
}

/// A task's card and the card that one is part of.
type Place = (u64, Option<u64>);

struct Numbering {
    last: HashMap<String, u64>,
    existing: HashSet<(String, u64)>,
    index: HashMap<String, usize>,
    cards: Vec<Card>,
    numbered: Vec<Option<Place>>,
}

impl Numbering {
    fn new(state: &State) -> Self {
        let mut this = Self {
            last: HashMap::new(),
            existing: HashSet::new(),
            index: state
                .tasks
                .iter()
                .enumerate()
                .map(|(index, task)| (task.id.clone(), index))
                .collect(),
            cards: state.cards.clone(),
            numbered: vec![None; state.tasks.len()],
        };
        for group in &state.groups {
            if let Some(count) = group.card_count {
                this.see(&group.id, count);
            }
        }
        let own = state
            .cards
            .iter()
            .map(|card| (card.group_id.as_str(), card.number));
        let taken = state
            .tasks
            .iter()
            .filter_map(|task| Some((task_group(state, task)?, task.card?)));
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
        state: &State,
        id: Option<&String>,
        trail: &mut HashSet<usize>,
    ) -> Option<u64> {
        let index = *self.index.get(id?)?;
        self.number(state, index, trail).map(|(card, _)| card)
    }

    fn number(&mut self, state: &State, index: usize, trail: &mut HashSet<usize>) -> Option<Place> {
        if let Some(place) = self.numbered[index] {
            return Some(place);
        }
        let task = &state.tasks[index];
        if let Some(card) = task.card {
            self.numbered[index] = Some((card, task.card_parent));
            return self.numbered[index];
        }
        let group = task_group(state, task)?;
        if !trail.insert(index) {
            return None;
        }
        let handed_on_from = self.card_of(state, task.parent_task_id.as_ref(), trail);
        let parent = match &task.card_batch {
            Some(batch) => {
                let known = self.cards.iter().find(|card| card.key == batch.key);
                Some(match known {
                    Some(card) => card.number,
                    None => {
                        let number = self.next(group);
                        self.cards.push(Card {
                            number,
                            group_id: group.to_owned(),
                            title: batch.title.clone(),
                            key: batch.key.clone(),
                            parent: handed_on_from,
                            ..Card::default()
                        });
                        number
                    }
                })
            }
            None => handed_on_from,
        };
        let taken_over = self.card_of(state, task.supersedes.as_ref(), trail);
        let named = card_reference(&task.title)
            .filter(|card| self.existing.contains(&(group.to_owned(), *card)));
        let card = taken_over.or(named).unwrap_or_else(|| self.next(group));
        self.existing.insert((group.to_owned(), card));
        trail.remove(&index);
        self.numbered[index] = Some((card, parent));
        self.numbered[index]
    }
}

/// `cardText`: a card's own words, without the `card #N:` it was handed with.
pub fn card_text(task: &Task) -> String {
    let title = task.card_text.as_ref().unwrap_or(&task.title);
    js_trim(without_card_prefix(title).unwrap_or(title)).to_owned()
}

fn without_card_prefix(title: &str) -> Option<&str> {
    let title = title.trim_start_matches(is_js_space);
    let word = title.get(..4)?;
    if !word.eq_ignore_ascii_case("card") {
        return None;
    }
    let rest = title[4..]
        .trim_start_matches(is_js_space)
        .strip_prefix('#')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = rest[digits..].trim_start_matches(is_js_space);
    Some(rest.strip_prefix(':').unwrap_or(rest))
}

fn joined(parts: [&str; 3]) -> String {
    let parts: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("\n\n")
}

/// The one card about the issue a hand-off names first, when nobody is on that card: the same work
/// handed out again without its card number stays on its card instead of making another.
fn card_of_issue(state: &State, task: &Task, group_id: &str) -> Option<u64> {
    let issue = primary_issue_reference(&task.title)?;
    let mut newest: BTreeMap<u64, &Task> = BTreeMap::new();
    for other in &state.tasks {
        let about = primary_issue_reference(&card_text(other));
        if task_group(state, other) == Some(group_id)
            && other.assigned_by.is_some()
            && about.as_ref() == Some(&issue)
            && let Some(card) = other.card
        {
            newest.insert(card, other);
        }
    }
    let mut free = newest.iter().filter(|(_, last)| {
        last.waits_in_queue() || matches!(last.status.as_str(), "stopped" | "failed")
    });
    let card = free.next().map(|(card, _)| *card)?;
    free.next().is_none().then_some(card)
}

/// `takePoolCards`: hand-offs that name a card nobody is on take it. A waiting card leaves the
/// pool, and one whose member stopped or failed is taken over with the work so far. Returns each
/// waiting task that left, with the hand-off that took its place.
pub fn take_pool_cards(
    state: &State,
    assigned: &mut [Task],
    group_id: &str,
) -> HashMap<String, String> {
    let mut taken = HashMap::new();
    for task in assigned {
        let named = card_reference(&task.title);
        let Some(number) = named.or_else(|| card_of_issue(state, task, group_id)) else {
            continue;
        };
        let entry = state.tasks.iter().find(|candidate| {
            !taken.contains_key(&candidate.id)
                && candidate.waits_in_queue()
                && candidate.queue_group() == Some(group_id)
                && candidate.card == Some(number)
        });
        if let Some(entry) = entry {
            taken.insert(entry.id.clone(), task.id.clone());
            let words = card_text(entry);
            task.title = joined([
                &format!("card #{number}: {words}"),
                &work_so_far_text(entry),
                js_trim(&task.title),
            ]);
            task.card_text = Some(words);
            task.card = Some(number);
            if entry.supersedes.is_some() {
                task.supersedes.clone_from(&entry.supersedes);
            }
            if entry.card_parent.is_some() {
                task.card_parent = entry.card_parent;
            }
            continue;
        }
        let held: Vec<&Task> = state
            .tasks
            .iter()
            .filter(|candidate| {
                candidate.card == Some(number)
                    && !candidate.waits_in_queue()
                    && state
                        .agent(&candidate.agent_id)
                        .is_some_and(|agent| agent.group_id.as_deref() == Some(group_id))
            })
            .collect();
        let on_card = team_work::card_work(&held);
        let (Some(first), Some(latest)) = (on_card.first(), on_card.last()) else {
            continue;
        };
        if latest.status != "stopped" && latest.status != "failed" {
            continue;
        }
        let words = latest.card_text.clone().unwrap_or_else(|| card_text(first));
        task.title = joined([
            &format!("card #{number}: {words}"),
            &work_so_far_text(latest),
            js_trim(&task.title),
        ]);
        task.card_text = Some(words);
        task.card = Some(number);
        task.supersedes = Some(latest.id.clone());
        if first.card_parent.is_some() {
            task.card_parent = first.card_parent;
        }
    }
    taken
}

/// `boardTasks`: one task per card, without the user's own requests and the ones taken over.
pub fn board_tasks<'a>(tasks: &[&'a Task]) -> Vec<&'a Task> {
    let handed: Vec<&Task> = tasks
        .iter()
        .copied()
        .filter(|task| task.assigned_by.is_some())
        .collect();
    let taken_over: HashSet<&str> = handed
        .iter()
        .filter_map(|task| task.supersedes.as_deref())
        .collect();
    let latest: Vec<&Task> = handed
        .into_iter()
        .filter(|task| !taken_over.contains(task.id.as_str()))
        .collect();
    // The list's order says nothing about age: a waiting card stands where its queue puts it.
    let age = |task: &Task| (task.is_open(), task.started_at.clone());
    let mut newest: HashMap<u64, &Task> = HashMap::new();
    for &task in &latest {
        let Some(card) = task.card else { continue };
        let held = newest.entry(card).or_insert(task);
        if age(task) >= age(held) {
            *held = task;
        }
    }
    latest
        .into_iter()
        .filter(|task| {
            task.card
                .and_then(|card| newest.get(&card))
                .is_none_or(|newest| newest.id == task.id)
        })
        .collect()
}
