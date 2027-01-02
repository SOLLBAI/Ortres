//! What a team's board says (`TeamTasksPanel.tsx`, `teamTaskBoard.ts`): one card for each piece
//! of work, in columns by where it stands. Nothing here knows of the window.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::strings as s;
use crate::screens::agents::strings::with;
use crate::screens::agents::workspace::cards::{
    BoardCard, Stage, board_cards, board_tasks, card_number, is_looked_after, is_waiting_in_queue,
    rests_in_working, task_group, team_tasks,
};
use crate::screens::agents::workspace::document::{
    agent, by_id, flag, group, list, manager_id, members, millis, some_text, text, texts,
};
use crate::screens::agents::workspace::queue::{Wait, waits};

/// The Done column shows this many of the newest cards until the user asks for all of them.
pub const DONE_SHOWN: usize = 20;

/// The app's one status palette (`statusPalette.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Idle,
    Running,
    NeedsYou,
    Failed,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub name: String,
    pub color: String,
    pub avatar: Option<String>,
}

impl Person {
    fn of(agent: &Value) -> Self {
        Self {
            id: text(agent, "id").to_owned(),
            name: text(agent, "name").to_owned(),
            color: text(agent, "color").to_owned(),
            avatar: some_text(agent, "avatar").map(str::to_owned),
        }
    }
}

/// Edits of a card that still waits in To do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Queued {
    /// The member it is for.
    pub pool: Option<String>,
    pub urgent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueLink {
    pub number: u64,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub task_id: String,
    pub number: Option<u64>,
    /// Its place in To do: 1 goes out next.
    pub place: Option<usize>,
    pub part_of: Option<String>,
    pub sub_cards: usize,
    pub issue: Option<IssueLink>,
    pub title: String,
    pub description: String,
    pub tone: Tone,
    /// What the dot means, for a screen reader.
    pub status: &'static str,
    pub status_word: Option<&'static str>,
    /// Short lines under the title, and how many lines each may take.
    pub lines: Vec<(String, Option<usize>)>,
    pub branch: Option<String>,
    pub owner: Option<Person>,
    /// Who may take it, while nobody has it.
    pub holder: String,
    pub urgent: bool,
    /// What the member wrote, folded: a heading, the text and the words that open it.
    pub answers: Vec<(Option<&'static str>, String, &'static str)>,
    pub queued: Option<Queued>,
    /// A planned task that waits for the user to hand it to its member, who is free.
    pub can_send: bool,
    pub can_complete: bool,
    pub can_return: bool,
    /// The number that takes the card off the board.
    pub can_remove: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Board {
    /// In the order of [`Stage::ALL`].
    pub columns: [Vec<Card>; 5],
    pub done: usize,
    pub count: usize,
    /// The members that hold cards, and how many.
    pub owners: Vec<(Person, usize)>,
    /// The waiting cards of the whole team, in the order they are given out.
    pub waiting: usize,
    /// The members that take work, the free ones first.
    pub workers: Vec<Person>,
    pub free: HashSet<String>,
}

fn github_issue(text: &str) -> Option<IssueLink> {
    text.split(|c: char| c.is_whitespace() || "<>()[]\"'".contains(c))
        .filter(|word| word.starts_with("https://"))
        .find_map(|word| {
            let url = ortres_shared::url::parse_url(word.trim_end_matches(['.', ',', ';']), None)?;
            if url.scheme() != "https"
                || url.host_str() != Some("github.com")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port().is_some()
            {
                return None;
            }
            let path = url.path().trim_end_matches('/');
            let mut parts = path.strip_prefix('/')?.split('/');
            let (owner, repo, section, number) =
                (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            if owner.is_empty()
                || repo.is_empty()
                || section != "issues"
                || parts.next().is_some()
                || !number.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            let number = number.parse().ok().filter(|number| *number > 0)?;
            Some(IssueLink {
                number,
                url: url.into(),
            })
        })
}

/// A GitHub issue reference written alongside its title.
pub fn split_issue(title: &str) -> (Option<String>, String) {
    for (at, _) in title.match_indices('#') {
        let before = title[..at].chars().next_back();
        let digits = title[at + 1..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let end = at + 1 + digits;
        let ends = title[end..]
            .chars()
            .next()
            .is_none_or(|next| !(next.is_ascii_alphanumeric() || next == '_'));
        let starts = before.is_none_or(|before| before.is_whitespace() || before == '(');
        if digits == 0 || !ends || !starts {
            continue;
        }
        let head = &title[..at];
        let head = head.strip_suffix('(').unwrap_or(head);
        let tail = &title[end..];
        let tail = tail.strip_prefix(')').unwrap_or(tail);
        let mut rest = String::new();
        let mut spaces = 0;
        for letter in head.chars().chain(tail.chars()) {
            spaces = if letter.is_whitespace() {
                spaces + 1
            } else {
                0
            };
            if spaces < 2 {
                rest.push(letter);
            }
        }
        let rest = rest
            .trim_start_matches(|letter: char| {
                letter.is_whitespace() || matches!(letter, ':' | '–' | '—' | '-')
            })
            .trim_end();
        let rest = if rest.is_empty() { title } else { rest };
        return (Some(title[at..end].to_owned()), rest.to_owned());
    }
    (None, title.to_owned())
}

/// `stoppedTaskIds`: tasks whose run the user stopped, though they still say "running".
pub fn stopped_tasks(doc: &Value) -> HashSet<&str> {
    list(doc, "groupRequests")
        .iter()
        .filter(|request| {
            text(request, "status") == "running"
                && (request.get("interrupted").is_some() || flag(request, "stopRequested"))
        })
        .filter_map(|request| some_text(request, "handoffTaskId"))
        .collect()
}

struct Reader<'a> {
    doc: &'a Value,
    stopped: HashSet<&'a str>,
    cards: std::collections::BTreeMap<u64, BoardCard<'a>>,
    waits: HashMap<String, Wait>,
    waiting: Vec<&'a str>,
    branches: &'a dyn Fn(&str) -> Option<String>,
    can_edit: bool,
}

impl<'a> Reader<'a> {
    fn status(&self, task: &'a Value) -> &'a str {
        match text(task, "status") {
            "running" if self.stopped.contains(text(task, "id")) => "stopped",
            status => status,
        }
    }

    fn card(&self, task: &Value) -> Option<&BoardCard<'a>> {
        self.cards.get(&card_number(task, "card")?)
    }

    fn is_at_work(&self, member: &str) -> bool {
        list(self.doc, "groupRequests").iter().any(|request| {
            text(request, "agentId") == member && text(request, "status") == "running"
        })
    }

    fn is_looked_after(&self, task: &Value) -> bool {
        task_group(self.doc, task).is_some_and(|group| is_looked_after(self.doc, group, task))
    }

    fn stage(&self, task: &'a Value) -> Stage {
        let status = self.status(task);
        if status == "stopped" {
            let mut shown = task.clone();
            shown["status"] = "stopped".into();
            if rests_in_working(&shown) || self.is_looked_after(task) {
                return Stage::Working;
            }
            if !flag(task, "returned") {
                return Stage::NeedsYou;
            }
        }
        if let Some(card) = self.card(task) {
            return card.stage;
        }
        match status {
            "queued" => Stage::Todo,
            "running" => Stage::Working,
            "completed" => Stage::Done,
            _ if self.is_looked_after(task) => Stage::Working,
            _ => Stage::NeedsYou,
        }
    }

    fn names(&self, task: &Value, key: &str) -> Vec<String> {
        texts(task.get("queue").unwrap_or(&Value::Null), key)
            .iter()
            .filter_map(|id| Some(format!("@{}", text(agent(self.doc, id)?, "name"))))
            .collect()
    }

    fn holder(&self, task: &Value) -> String {
        if !is_waiting_in_queue(task) {
            return s::NOBODY_YET.to_owned();
        }
        let (pool, exclude) = (self.names(task, "pool"), self.names(task, "exclude"));
        if !pool.is_empty() {
            with(s::FOR, "names", &pool.join(", "))
        } else if !exclude.is_empty() {
            with(s::ANYONE_EXCEPT, "names", &exclude.join(", "))
        } else {
            s::MANAGER_ASSIGNS.to_owned()
        }
    }

    fn lines(&self, task: &'a Value, stage: Stage, stopped: bool) -> Vec<(String, Option<usize>)> {
        let mut lines = Vec::new();
        if let Some(wait) = self.waits.get(text(task, "id")) {
            lines.push((
                match wait {
                    Wait::After(tasks) => with(s::WAITING_AFTER, "tasks", &tasks.join(", ")),
                    Wait::Busy(names) => with(s::WAITING_BUSY, "names", &names.join(", ")),
                    Wait::Paused(names) => with(s::WAITING_PAUSED, "names", &names.join(", ")),
                },
                None,
            ));
        }
        if let Some(note) = task
            .get("unfinished")
            .filter(|_| stopped)
            .and_then(|unfinished| some_text(unfinished, "note"))
        {
            lines.push((note.to_owned(), Some(2)));
        }
        if task.get("returning").is_some() {
            lines.push((s::GOES_TO_TODO.to_owned(), None));
        }
        if stage == Stage::Checking
            && let Some(from) = some_text(task, "assignedBy").and_then(|id| agent(self.doc, id))
        {
            lines.push((with(s::DONE_BY, "name", text(from, "name")), None));
        }
        let after: Vec<String> = texts(task, "dependsOn")
            .into_iter()
            .map(|id| match by_id(list(self.doc, "tasks"), &id) {
                Some(task) => text(task, "title").to_owned(),
                None => id,
            })
            .collect();
        if !after.is_empty() {
            lines.push((with(s::AFTER, "titles", &after.join(", ")), None));
        }
        if let Some(output) = some_text(task, "expectedOutput") {
            lines.push((with(s::EXPECTED, "output", output), Some(2)));
        }
        if let Some(id) = some_text(task, "parentTodoId") {
            lines.push((with(s::PROJECT_TODO, "id", id), None));
        }
        lines
    }

    fn read(&self, task: &'a Value, stage: Stage) -> Card {
        let status = self.status(task);
        let card = self.card(task);
        let stopped = status == "stopped";
        let unfinished = task
            .get("unfinished")
            .filter(|_| stopped)
            .map(|unfinished| text(unfinished, "kind"));
        let cancelled = stopped && (flag(task, "cancelled") || unfinished == Some("working"));
        let (label, tone) = match status {
            "running" => (s::IN_PROGRESS, Tone::Running),
            "queued" => (s::WAITING, Tone::Idle),
            "failed" => (s::FAILED, Tone::Failed),
            "completed" => (s::DONE, Tone::Done),
            _ if cancelled => (s::STOPPED, Tone::Idle),
            _ => (s::STOPPED, Tone::NeedsYou),
        };
        let status_word = match unfinished.filter(|_| !flag(task, "cancelled")) {
            Some("blocked") => Some(s::WORD_BLOCKED),
            Some("working") => Some(s::WORD_NOT_FINISHED),
            Some(_) => Some(s::WORD_NO_ANSWER),
            None if cancelled && text(task, "status") == "running" => Some(s::WORD_STOPPING),
            None if cancelled => Some(s::WORD_STOPPED),
            None => match tone {
                Tone::Running if stage == Stage::Checking => Some(s::WORD_REVIEWING),
                Tone::Running => Some(s::WORD_WORKING),
                Tone::NeedsYou => Some(s::WORD_STOPPED),
                Tone::Failed => Some(s::WORD_FAILED),
                Tone::Done => Some(s::WORD_DONE),
                Tone::Idle => None,
            },
        };
        let waiting = is_waiting_in_queue(task);
        let returned = flag(task, "returned");
        let owner = agent(self.doc, text(task, "agentId")).filter(|_| !waiting && !returned);
        let description = text(task, "title").trim();
        let canonical = card.map_or(description, |card| card.title);
        let issue = some_text(task, "issueUrl")
            .and_then(github_issue)
            .or_else(|| github_issue(canonical))
            .or_else(|| github_issue(description));
        let headline = canonical
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default();
        let title = if let Some(link) = &issue {
            let headline = headline
                .strip_prefix('[')
                .and_then(|label| label.split_once("]("))
                .filter(|(_, target)| github_issue(target).as_ref() == Some(link))
                .map_or_else(
                    || headline.replace(&link.url, "").trim().to_owned(),
                    |(label, _)| label.to_owned(),
                );
            let (number, title) = split_issue(&headline);
            if number.as_deref() == Some(format!("#{}", link.number).as_str()) {
                title
            } else if headline.is_empty() {
                format!("#{}", link.number)
            } else {
                headline
            }
        } else {
            headline.to_owned()
        };
        let queue = task.get("queue").filter(|_| waiting);
        let urgent = queue.is_some_and(|queue| flag(queue, "urgent"));
        let result = text(task, "result").trim();
        let work = text(task, "workSoFar").trim();
        let mut answers = Vec::new();
        if status != "running" && !result.is_empty() {
            answers.push((None, result.to_owned(), s::SHOW_ANSWER));
        }
        if text(task, "status") == "stopped" && !work.is_empty() {
            answers.push((Some(s::WORK_SO_FAR), work.to_owned(), s::SHOW_WORK_SO_FAR));
        }
        let in_hand =
            matches!(text(task, "status"), "running" | "queued") || task.get("returning").is_some();
        Card {
            task_id: text(task, "id").to_owned(),
            number: card.map(|card| card.number),
            place: (stage == Stage::Todo)
                .then(|| {
                    let id = text(task, "id");
                    self.waiting.iter().position(|held| *held == id)
                })
                .flatten()
                .map(|place| place + 1),
            part_of: card.and_then(|card| card.parent).map(|parent| {
                let title = self
                    .cards
                    .get(&parent)
                    .map_or_else(String::new, |parent| format!(" {}", parent.title));
                format!("↳ #{parent}{title}")
            }),
            sub_cards: card.map_or(0, |card| card.children.len()),
            issue,
            title,
            description: if description.is_empty() {
                canonical
            } else {
                description
            }
            .to_owned(),
            tone,
            status: label,
            status_word,
            lines: self.lines(task, stage, stopped),
            branch: owner
                .filter(|_| matches!(status, "running" | "stopped"))
                .and_then(|owner| (self.branches)(some_text(owner, "threadId")?)),
            owner: owner.map(Person::of),
            holder: self.holder(task),
            urgent,
            answers,
            queued: queue.filter(|_| self.can_edit).map(|queue| Queued {
                pool: texts(queue, "pool").into_iter().next(),
                urgent,
            }),
            can_send: self.can_edit
                && status == "queued"
                && !waiting
                && owner.is_some_and(|owner| !self.is_at_work(text(owner, "id"))),
            can_complete: self.can_edit && matches!(status, "running" | "stopped"),
            can_return: self.can_edit
                && !matches!(status, "completed" | "queued")
                && task.get("card").is_some()
                && !returned
                && task.get("returning").is_none(),
            can_remove: card_number(task, "card").filter(|_| self.can_edit && !in_hand),
        }
    }
}

/// The board of one team. `branches` names the branch of a thread, and `member` keeps only the
/// cards of one member.
pub fn board(
    doc: &Value,
    group_id: &str,
    member: Option<&str>,
    branches: &dyn Fn(&str) -> Option<String>,
    can_edit: bool,
) -> Board {
    let assigned = board_tasks(&team_tasks(doc, group_id));
    let manager = group(doc, group_id).and_then(manager_id);
    let reader = Reader {
        doc,
        stopped: stopped_tasks(doc),
        cards: board_cards(doc, group_id),
        waits: waits(doc, group_id),
        waiting: assigned
            .iter()
            .filter(|task| is_waiting_in_queue(task))
            .map(|task| text(task, "id"))
            .collect(),
        branches,
        can_edit,
    };
    let held_by = |task: &Value| {
        (!is_waiting_in_queue(task) && !flag(task, "returned"))
            .then(|| text(task, "agentId").to_owned())
    };
    let mut held: HashMap<String, usize> = HashMap::new();
    for owner in assigned.iter().filter_map(|task| held_by(task)) {
        *held.entry(owner).or_default() += 1;
    }
    let mut columns: [Vec<&Value>; 5] = Default::default();
    for task in &assigned {
        if member.is_none_or(|member| held_by(task).as_deref() == Some(member)) {
            columns[reader.stage(task) as usize].push(task);
        }
    }
    // To do lists the queue in its order, then the cards outside it.
    columns[Stage::Todo as usize].sort_by_key(|task| !is_waiting_in_queue(task));
    for stage in [Stage::NeedsYou, Stage::Done] {
        columns[stage as usize].sort_by_key(|task| {
            let at = some_text(task, "finishedAt").unwrap_or_else(|| text(task, "startedAt"));
            std::cmp::Reverse(millis(at).unwrap_or_default())
        });
    }
    let people = members(doc, group_id);
    let workers: Vec<&Value> = people
        .iter()
        .copied()
        .filter(|member| Some(text(member, "id")) != manager)
        .collect();
    let mut index = 0;
    Board {
        done: assigned
            .iter()
            .filter(|task| text(task, "status") == "completed")
            .count(),
        count: assigned.len(),
        owners: people
            .iter()
            .filter_map(|member| {
                let count = held.get(text(member, "id"))?;
                Some((Person::of(member), *count))
            })
            .collect(),
        waiting: reader.waiting.len(),
        workers: workers.iter().map(|member| Person::of(member)).collect(),
        free: workers
            .iter()
            .filter(|member| text(member, "status") == "idle")
            .map(|member| text(member, "id").to_owned())
            .collect(),
        columns: columns.map(|tasks| {
            let stage = Stage::ALL[index];
            index += 1;
            tasks.iter().map(|task| reader.read(task, stage)).collect()
        }),
    }
}
