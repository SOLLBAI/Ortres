//! Port of `apps/server/src/team/teamDocument.ts` from `numberNewCards` to the end: the cards a
//! manager queues, moves and removes, and the team's rules.

use std::collections::{BTreeMap, HashSet};

use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::team_work::{card_holders, card_of_key, card_reference};
use serde_json::Value;

use super::workflow_proposal::{
    card_list, card_tasks, field, group_requests, handoff_name, unique_cards,
};
use super::{TeamDocument, TeamDocumentGroup, TeamDocumentTask, manager_id_of};

/// Card numbers told to a manager in its turn, before the team chat has made the cards.
pub type PromisedCards = BTreeMap<u64, String>;

fn plain_key(key: &str) -> String {
    js_trim(key).to_lowercase()
}

/// Numbers the new cards of a `team_queue_add` call, `(key, task)` pairs, so the manager can hand
/// them out in the same turn. The refusal is the error.
pub fn number_new_cards(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    promised: &mut PromisedCards,
    tasks: &[(&str, &str)],
) -> Result<String, String> {
    let in_group: HashSet<&str> = doc
        .agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group.id.as_str()))
        .map(|agent| agent.id.as_str())
        .collect();
    let parents = doc
        .extra
        .get("cards")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|card| field(card, "groupId") == Some(group.id.as_str()))
        .filter_map(|card| card.get("number").and_then(Value::as_u64));
    let on_tasks = doc.tasks.iter().filter_map(|task| {
        let ours = task
            .queue
            .as_ref()
            .is_some_and(|queue| queue.group_id == group.id)
            || in_group.contains(task.agent_id.as_str());
        task.card.filter(|_| ours)
    });
    let used: Vec<u64> = std::iter::once(group.card_count.unwrap_or(0))
        .chain(parents)
        .chain(on_tasks)
        .collect();
    let on_board: HashSet<u64> = used.iter().copied().collect();
    promised.retain(|card, _| !on_board.contains(card));
    let waiting: HashSet<String> = doc
        .tasks
        .iter()
        .filter_map(|task| {
            let queue = task.queue.as_ref()?;
            (queue.group_id == group.id && task.status == "queued").then(|| plain_key(&queue.key))
        })
        .chain(promised.values().map(|key| plain_key(key)))
        .collect();
    let mut seen = HashSet::new();
    let twice = tasks.iter().find(|(key, _)| {
        let key = plain_key(key);
        let known = waiting.contains(&key) || seen.contains(&key);
        seen.insert(key);
        known
    });
    if let Some((key, _)) = twice {
        return Err(format!(
            "Nothing was queued: a card called \"{key}\" is already waiting in To do. Change it with team_queue_edit, or give the new work another key."
        ));
    }
    let highest = used.iter().chain(promised.keys()).copied().max();
    let first = highest.unwrap_or(0).saturating_add(1);
    let mut made = 0;
    let numbers: Vec<String> = tasks
        .iter()
        .zip(first..)
        .map(|((key, task), next)| {
            let joins = card_reference(task).filter(|named| on_board.contains(named));
            if joins.is_none() {
                promised.insert(next, (*key).to_owned());
                made += 1;
            }
            let verb = if joins.is_some() { "goes on" } else { "is" };
            format!("\"{key}\" {verb} card #{}", joins.unwrap_or(next))
        })
        .collect();
    // The team chat reads the first number of this text (firstNewCard), so it stays in front.
    let head = if made == 0 {
        String::new()
    } else if tasks.len() == 1 {
        format!("Card #{first}. ")
    } else {
        let last = first.saturating_add(tasks.len() as u64 - 1);
        format!("Cards #{first} to #{last}. ")
    };
    Ok(format!("{head}{}.", numbers.join(", ")))
}

/// Why cards cannot be moved in To do: each must wait there, or have been queued this turn.
pub fn move_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    cards: &[u64],
    promised: &PromisedCards,
) -> Option<String> {
    let mut not_waiting = unique_cards(cards);
    not_waiting.retain(|&card| {
        !promised.contains_key(&card)
            && !card_tasks(doc, group, card)
                .iter()
                .any(|task| task.queue.is_some() && task.status == "queued")
    });
    if not_waiting.is_empty() {
        return None;
    }
    let verb = if not_waiting.len() == 1 { "is" } else { "are" };
    Some(format!(
        "Nothing was moved: {} {verb} not waiting in To do. Only cards in To do have a place in the queue; take a card back from its member with team_task_return, which can also give its place.",
        card_list(&not_waiting)
    ))
}

/// Why `to` names nobody the queue can give work to: a name that is not in the roster.
pub fn unknown_member_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    names: &[&str],
) -> Option<String> {
    let manager = manager_id_of(group);
    let known: HashSet<String> = doc
        .agents
        .iter()
        .filter(|agent| {
            agent.group_id.as_deref() == Some(group.id.as_str())
                && Some(&agent.id) != manager.as_ref()
        })
        .map(|agent| handoff_name(&agent.name))
        .collect();
    let unknown: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| {
            let name = handoff_name(name);
            name != "any" && !known.contains(&name)
        })
        .collect();
    if unknown.is_empty() {
        return None;
    }
    let verb = if unknown.len() == 1 { "is" } else { "are" };
    Some(format!(
        "Nothing was changed: {} {verb} not a member who can take work. Use names exactly as in the team roster, or \"any\".",
        unknown.join(", ")
    ))
}

/// The task handed to a member that its current run is on.
pub fn running_handoff_task<'a>(doc: &'a TeamDocument, member_id: &str) -> Option<&'a str> {
    let request = group_requests(doc).iter().rev().find(|request| {
        field(request, "status") == Some("running") && field(request, "agentId") == Some(member_id)
    })?;
    field(request, "handoffTaskId")
}

/// The card a `team_queue_remove` key names, with the tasks that hold it.
fn removal_target<'a>(
    doc: &'a TeamDocument,
    group: &TeamDocumentGroup,
    key: &str,
) -> (Option<u64>, Vec<&'a TeamDocumentTask>) {
    let wanted = plain_key(key);
    let keyed = doc.tasks.iter().rev().find(|task| {
        task.queue
            .as_ref()
            .is_some_and(|queue| queue.group_id == group.id && plain_key(&queue.key) == wanted)
    });
    let card = card_of_key(key).or_else(|| keyed.and_then(|task| task.card));
    let tasks = match card {
        None => keyed.into_iter().collect(),
        Some(card) => card_holders(
            &card_tasks(doc, group, card),
            manager_id_of(group).as_deref(),
        ),
    };
    (card, tasks)
}

fn promised_key_set(promised: &PromisedCards) -> HashSet<String> {
    promised.values().map(|key| plain_key(key)).collect()
}

fn not_promised(
    promised: &PromisedCards,
    promised_keys: &HashSet<String>,
    key: &str,
    card: Option<u64>,
) -> bool {
    !promised_keys.contains(&plain_key(key))
        && card.is_none_or(|card| !promised.contains_key(&card))
}

/// Whether a key names a card that is neither on the board nor promised.
pub fn names_unknown_card(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    keys: &[&str],
    promised: &PromisedCards,
) -> bool {
    let promised_keys = promised_key_set(promised);
    keys.iter().any(|key| {
        let (card, tasks) = removal_target(doc, group, key);
        tasks.is_empty() && not_promised(promised, &promised_keys, key, card)
    })
}

/// Why `team_queue_remove` would leave cards on the board, or `None` when all of them can go.
pub fn remove_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    keys: &[&str],
    promised: &PromisedCards,
) -> Option<String> {
    let promised_keys = promised_key_set(promised);
    // A run that waits for the user's Continue still has its card, though its task reads as stopped.
    let waiting_runs: HashSet<&str> = group_requests(doc)
        .iter()
        .filter(|request| {
            field(request, "status") == Some("running") && request.get("interrupted").is_some()
        })
        .filter_map(|request| field(request, "handoffTaskId"))
        .collect();
    let mut unknown = Vec::new();
    let mut working = Vec::new();
    let mut seen = HashSet::new();
    for &key in keys {
        if !seen.insert(key) {
            continue;
        }
        let (card, tasks) = removal_target(doc, group, key);
        if tasks.is_empty() {
            if not_promised(promised, &promised_keys, key, card) {
                unknown.push(key);
            }
            continue;
        }
        // A waiting task can go even while a member works on earlier work of the same card.
        if tasks
            .iter()
            .any(|task| task.queue.is_some() && task.status == "queued")
        {
            continue;
        }
        if tasks.iter().any(|task| {
            task.status == "running"
                || task.status == "queued"
                || waiting_runs.contains(task.id.as_str())
        }) {
            working.push(key);
        }
    }
    if unknown.is_empty() && working.is_empty() {
        return None;
    }
    let mut lines = vec!["Nothing was removed.".to_string()];
    if !unknown.is_empty() {
        lines.push(format!("Not on the team's board: {}.", unknown.join(", ")));
    }
    if !working.is_empty() {
        lines.push(format!(
            "A member is still working on: {}. Stop it with team_cancel, then remove the card in your next turn.",
            working.join(", ")
        ));
    }
    lines.push("Call it again with the other cards only.".to_string());
    Some(lines.join(" "))
}

/// The web's limit on a team's rules (teamUserRules.ts), so a refused rule is refused here too.
const TEAM_RULE_LIMIT: usize = 20;

const RULES_LOCKED: &str = "Not changed: the user turned off changing rules from the chat. They can change them under Rules in the team panel.";

fn collapsed(text: &str) -> String {
    text.split(is_js_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn rule_key(text: &str) -> String {
    let text = collapsed(text);
    let text = text
        .strip_prefix("- ")
        .or_else(|| text.strip_prefix("* "))
        .unwrap_or(&text);
    text.to_lowercase()
}

fn rule_texts(group: &TeamDocumentGroup) -> impl Iterator<Item = &str> {
    group.rules.iter().flatten().map(|rule| rule.text.as_str())
}

fn chat_rules_off(group: &TeamDocumentGroup) -> bool {
    group.rules_from_chat == Some(Value::Bool(false))
}

/// Why `team_rule_add` would not add this rule, or `None` when it would.
pub fn rule_add_refusal(group: &TeamDocumentGroup, rule: &str) -> Option<String> {
    if chat_rules_off(group) {
        return Some("Not added: the user turned off adding rules from the chat. They can add it under Rules in the team panel.".to_string());
    }
    let text = collapsed(rule).to_lowercase();
    if rule_texts(group).any(|existing| existing.to_lowercase() == text) {
        return Some("Not added: the team already has this rule.".to_string());
    }
    (rule_texts(group).count() >= TEAM_RULE_LIMIT).then(|| {
        format!(
            "Not added: the team already has {TEAM_RULE_LIMIT} rules. The user must remove one first."
        )
    })
}

fn unknown_rules(group: &TeamDocumentGroup, rules: &[&str]) -> Option<String> {
    let known: HashSet<String> = rule_texts(group).map(rule_key).collect();
    let unknown: Vec<String> = rules
        .iter()
        .filter(|rule| !known.contains(&rule_key(rule)))
        .map(|rule| format!("\"{rule}\""))
        .collect();
    if unknown.is_empty() {
        return None;
    }
    let list = rule_texts(group)
        .map(|rule| format!("- {rule}"))
        .collect::<Vec<_>>()
        .join("\n");
    let have = if list.is_empty() {
        "It has no rules.".to_string()
    } else {
        format!("Give a rule word for word. The team's rules:\n{list}")
    };
    Some(format!(
        "Nothing was changed: the team has no rule {}. {have}",
        unknown.join(", ")
    ))
}

/// Why `team_rule_update` would not change this rule, or `None` when it would.
pub fn rule_update_refusal(
    group: &TeamDocumentGroup,
    rule: &str,
    new_rule: &str,
) -> Option<String> {
    if chat_rules_off(group) {
        return Some(RULES_LOCKED.to_string());
    }
    if let Some(unknown) = unknown_rules(group, &[rule]) {
        return Some(unknown);
    }
    let taken = rule_texts(group).any(|existing| {
        rule_key(existing) == rule_key(new_rule) && rule_key(existing) != rule_key(rule)
    });
    taken.then(|| {
        "Nothing was changed: another rule already says that. Remove this one with team_rule_remove instead.".to_string()
    })
}

/// Why `team_rule_remove` would not remove these rules, or `None` when it would.
pub fn rule_remove_refusal(group: &TeamDocumentGroup, rules: &[&str]) -> Option<String> {
    if chat_rules_off(group) {
        return Some(RULES_LOCKED.to_string());
    }
    unknown_rules(group, rules)
}
