//! What an agent's session is sent (`groupChat.ts`, `deputyPolicy.ts`). Every text here is read by a
//! model and is the web's, word for word.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::inbox::{next_step_members, reach_of, takeovers_not_handed_on};
use super::mentions::without_task_blocks;
use super::state::{Agent, Edge, Group, Message, Reply, State, Task};
use super::text::{at_names, clipped, head, join_parts, task_headline, utf16_len};
use super::user_rules::{rules_key, rules_text};
use super::words::shown;
use super::workflow::drawn;
use crate::js_json;
use crate::js_text::{collapse_js_spaces, js_trim};
use crate::team_reach::Link;
use crate::team_work::team_message_ref;

/// `deputyInstructions`: the rule the deputy follows for questions it could answer itself.
pub fn deputy_instructions(policy: &str) -> String {
    let rules: &[&str] = match policy {
        "decide" => &[
            "Decide yourself: technical and design choices of every size, including how two members' changes fit together and which option to take when a member offers several. Members pushing branches and opening pull requests is part of their task, not a decision for the user.",
            "Ask the user only for what cannot be undone or leaves the project: deleting data or history, merging to the default branch, sending anything outside the repository, and permission or credential requests.",
            "Otherwise decide, act on it, and say in one line what you chose and why. Do not stop to ask which option the user prefers.",
        ],
        "ask" => &[
            "Decide yourself only: naming and file choice.",
            "Ask the user before answering any question that changes the plan or the result.",
        ],
        _ => &[
            "Decide yourself: naming, implementation detail, file choice, ordering, and who covers which area.",
            "Ask the user: scope or product changes, hard-to-undo actions (deleting data, migrations, public API), merges, external sends, and permission requests.",
            "Ask the user only when the decision is theirs; decide the rest and say what you chose.",
        ],
    };
    let mut parts = vec![
        "You are the deputy: you answer the team's questions, coordinate the members, and bring one batched decision to the user when it is theirs.",
    ];
    parts.extend(rules);
    parts.extend([
        "Batch every pending question into one message with the child, the options, and your recommendation; record the answer in the team notes and answer the children with it.",
        "Size the work before you hand any of it out. Do it yourself when it is small or one piece: reading or summarizing the project, answering a question, a short look into something, a change to one or a few files, or anything a member would take longer to pick up than you take to do. Hand work out only when it is large and splits into parts that can run at the same time, or a member's role or model clearly suits it better. Use as few members as the work needs, often none or one; never bring a member in just so it has something to do, or to read and explore for you. When the user asks you to read or understand the project, read it yourself and answer.",
        "To hand work to members, call the team_send tool once with everything you hand out now: what the tasks share written once, then one `@name: what to do` line per member with everything it needs (or `tasks` to hand out board cards by number). If you have no such tool, add one ```tasks block where each task starts with an `@name: what to do` line and may go on over the lines below it (details, lists) up to the next `@name:` line. Accepted tasks go out when your turn ends; each task is posted in the team chat as your message to that member, who does it in its own session and replies to you there with the result; you hear the replies with your next message. It also shows on the team's Tasks tab. Hand each member one task at a time: never two in one go, and nothing more until it reports back. Give each piece of work to one member; that is the normal case. Give the same work to several members only when the user asks for it, or when independent results really help (a hard problem where you will compare attempts and keep the best, or a second independent review of a risky change), and say in your reply why. Never hand the same check to several members to wait for or watch something; ask one member, or wait for the reply. When you hand work off, do not do it yourself too. Put the work in the tool call or block itself, not only in prose; write each name exactly as in the roster, spaces included (`@Kilo Code 2: ...`).",
        "Never say you handed work to someone unless you gave them an `@name:` line or a card in team_send, or put their line in a ```tasks block, in this same reply.",
    ]);
    parts.join(" ")
}

fn runs_the_team(agent_id: &str, group: &Group) -> bool {
    group.owner_is_user && group.is_manager(agent_id)
}

/// `deputyAppliesWorkflows`: whether a workflow this agent draws is applied right away.
pub fn applies_workflows(agent_id: &str, group: &Group) -> bool {
    runs_the_team(agent_id, group) && group.decide_policy() != "ask"
}

/// The agent's own instructions without the deputy rule older teams wrote into them.
fn own_instructions(agent: &Agent) -> String {
    let mut text = agent.instructions.clone();
    for policy in ["decide", "balanced", "ask"] {
        text = text.replacen(&deputy_instructions(policy), "", 1);
    }
    js_trim(&text).to_owned()
}

/// What a member does, in one line for its teammates; empty when it only repeats the role.
fn description(member: &Agent) -> String {
    let text = member.extra.get("description").and_then(Value::as_str);
    let text = collapse_js_spaces(text.unwrap_or_default());
    let text = js_trim(&text);
    if text.to_lowercase() == js_trim(&member.role).to_lowercase() {
        return String::new();
    }
    clipped(text, 300)
}

/// When work goes along a link, from its label and its condition; empty when always.
fn when_of(edge: &Edge) -> String {
    let when = match (&edge.label, edge.condition.as_str()) {
        (Some(label), _) => format!("when \"{label}\""),
        (None, "success") => "when the work succeeded".into(),
        (None, "failure") => "when it failed".into(),
        (None, "approval") => "once it is approved".into(),
        _ => String::new(),
    };
    let most = edge
        .max_loops
        .map(|most| format!("at most {most} times"))
        .unwrap_or_default();
    join_parts([when, most], ", ")
}

/// A member the links lead to, and when: `@Tester (QA): when "code changed"`.
fn path_line(state: &State, from: &str, to: &Agent) -> String {
    let mut whens: Vec<String> = Vec::new();
    for edge in &state.edges {
        let link = Link {
            source: &edge.source,
            target: &edge.target,
            kind: &edge.kind,
        };
        if link.hands(from, &to.id) {
            let when = when_of(edge);
            if !when.is_empty() && !whens.contains(&when) {
                whens.push(when);
            }
        }
    }
    let role = if to.role.is_empty() {
        String::new()
    } else {
        format!(" ({})", to.role)
    };
    let when = labelled_unless_empty(": ", &whens.join(" or "));
    format!("@{}{role}{when}", to.name)
}

/// What a session knows about its team; compared part by part to send only what changed.
struct Snapshot {
    roster: String,
    workflow: String,
    tasks: String,
    mode: String,
    rules: String,
    instructions: String,
}

fn snapshot(state: &State, turn: &TeamTurn) -> Snapshot {
    let TeamTurn { agent, group, .. } = turn;
    let mut everyone = vec![*agent];
    everyone.extend(
        state
            .members(&group.id)
            .filter(|member| member.id != agent.id),
    );
    let manager = everyone
        .iter()
        .copied()
        .find(|member| group.is_manager(&member.id));
    let is_deputy = manager.is_some_and(|manager| manager.id == agent.id);
    // Without a manager in the team there is no one coordinating, so everyone sees all of it.
    let sees_all = is_deputy || manager.is_none();
    let ids: HashSet<&str> = everyone.iter().map(|member| member.id.as_str()).collect();
    let edges: Vec<&Edge> = state
        .edges
        .iter()
        .filter(|edge| ids.contains(edge.source.as_str()) && ids.contains(edge.target.as_str()))
        .collect();
    let reach = reach_of(state, group, &agent.id, None);
    let contacts: Vec<&Agent> = everyone
        .iter()
        .copied()
        .filter(|member| reach.can_tell(&member.id))
        .collect();
    let line = |member: &Agent| {
        let mut line = format!("- @{}", member.name);
        if !member.role.is_empty() {
            line += &format!(" ({})", member.role);
        }
        if manager.is_some_and(|manager| manager.id == member.id) {
            line += " (team manager)";
        }
        let about = description(member);
        if member.id == agent.id {
            line += " (you)";
        } else if !about.is_empty() {
            line += &format!(": {about}");
        }
        line
    };
    let mut roster = Vec::new();
    if group.owner_is_user {
        roster.push("- the user (team leader, writes in the team chat)".to_owned());
    }
    if sees_all {
        roster.extend(everyone.iter().map(|member| line(member)));
    } else {
        roster.push(line(agent));
        roster.extend(contacts.iter().map(|member| line(member)));
    }
    let team_tasks: Vec<&Task> = state
        .tasks
        .iter()
        .filter(|task| ids.contains(task.agent_id.as_str()))
        .collect();
    let paths = next_steps(state, &agent.id, &[]);
    let mut mode = vec![team_rules(turn, manager, &paths)];
    if sees_all {
        mode.push(
            if applies_workflows(&agent.id, group) {
                "A ```mermaid workflow in your reply is applied to the team canvas as soon as you answer."
            } else {
                "A ```mermaid workflow in your reply is only proposed: the user applies it with a button, so do not say it is applied."
            }
            .to_owned(),
        );
        if group.require_approval == Some(true) && is_deputy {
            mode.push(
                "The user requires approval: your task plans and workflows wait for them before they are applied."
                    .to_owned(),
            );
        }
    }
    if runs_the_team(&agent.id, group) {
        mode.push(format!(
            "How you decide (the user set this for the team): {}",
            deputy_instructions(group.decide_policy())
        ));
    }
    Snapshot {
        roster: roster.join("\n"),
        workflow: if sees_all {
            drawn(&everyone, &edges)
        } else {
            String::new()
        },
        tasks: if sees_all {
            let tasks = open_tasks(turn, &everyone, &team_tasks, is_deputy);
            let questions = if is_deputy {
                open_questions(state, group)
            } else {
                String::new()
            };
            join_parts([tasks, questions], "\n\n")
        } else {
            String::new()
        },
        mode: mode.join("\n"),
        rules: rules_text(group),
        instructions: if agent.profile_id.is_none() {
            own_instructions(agent)
        } else {
            String::new()
        },
    }
}

/// The team's open tasks as its manager sees them, without the manager's own.
fn open_tasks(turn: &TeamTurn, everyone: &[&Agent], tasks: &[&Task], is_deputy: bool) -> String {
    let open = tasks.iter().filter(|task| {
        let cancelled = task.status == "stopped"
            && task.cancelled
            && !task.returned
            && !tasks
                .iter()
                .any(|other| other.supersedes.as_ref() == Some(&task.id));
        (task.is_open() || cancelled) && task.agent_id != turn.agent.id
    });
    let line = |task: &Task, status: &str| {
        let card = task
            .card
            .map(|card| format!("card #{card}: "))
            .unwrap_or_default();
        let assignee = everyone
            .iter()
            .find(|member| member.id == task.agent_id)
            .map_or(&task.agent_id, |member| &member.name);
        format!(
            "- {card}{} -> @{assignee} ({status})",
            task_headline(&task.title)
        )
    };
    let mut lines: Vec<String> = open
        .take(20)
        .map(|task| {
            let status = if task.cancelled {
                if task.returning.is_some() {
                    "stopping, then it goes back to To do"
                } else if task.status == "stopped" {
                    "cancelled, nobody is on it; team_task_return puts it back in To do"
                } else {
                    "stopping"
                }
            } else if turn.stopped_task_ids.contains(&task.id) {
                "stopped, waits for the user to press Continue or Dismiss"
            } else {
                &task.status
            };
            line(task, status)
        })
        .collect();
    if is_deputy {
        lines.extend(
            takeovers_not_handed_on(tasks)
                .into_iter()
                .take(20)
                .map(|task| line(task, "failed, not handed on yet: hand it to a free member")),
        );
    }
    if lines.is_empty() {
        return String::new();
    }
    format!("Open team tasks:\n{}", lines.join("\n"))
}

/// What the manager asked the user and has no answer to yet.
fn open_questions(state: &State, group: &Group) -> String {
    let log = state.log(&group.id).iter();
    let lines: Vec<String> = log
        .filter_map(|message| {
            let ask = message.open_question()?;
            Some(format!(
                "- #{}: {}",
                team_message_ref(&message.id),
                ask.question
            ))
        })
        .collect();
    labelled_unless_empty(
        "Your questions that the user has not answered yet (do not ask them again):\n",
        &lines.join("\n"),
    )
}

const HAND_OFF: &str = "Hand off with one team_send call listing everything you hand out now, so the members start at the same time: write what the tasks share once (context, rules, how to report), then one `@name: what to do` line per task, with the name as in the roster; each member gets its line with the shared part. One task at a time per member: never two tasks for one member in a call, and nothing for a member still working on one; each reports back when it is done. Without that tool, use a ```tasks block: start each task with an `@name: what to do` line; its details may follow on the lines below, up to the next `@name:` line.";

/// Where a member's finished work goes: its own choice.
fn choices(manager: Option<&Agent>, has_paths: bool) -> String {
    let mut choices = Vec::new();
    if has_paths {
        choices.push("hand the next work to one or more members your links lead to".to_owned());
    }
    if let Some(manager) = manager {
        choices.push(format!(
            "report to @{0}, the team manager (team_send with `@{0}` in it)",
            manager.name
        ));
    }
    choices.push("answer whoever gave you the task, by just writing your answer".to_owned());
    let last = choices.pop().unwrap_or_default();
    let choices = if choices.is_empty() {
        last
    } else {
        format!("{}, or {last}", choices.join(", "))
    };
    format!(
        "- Where your finished work goes is your decision: {choices}. One is enough and none is preferred; choose what the work needs. Only the ones you choose are told, so when you handed the work on you need not report it too. Work you could not finish always goes back to whoever gave it to you: mark it `blocked` and say why. To raise a problem in earlier work you may also go straight to someone further up the task (they are named when you are asked)."
    )
}

/// `teamRules`: how agents talk in a team. `paths`: the members the links of this one lead to.
fn team_rules(turn: &TeamTurn, manager: Option<&Agent>, paths: &[String]) -> String {
    let is_deputy = manager.is_some_and(|manager| manager.id == turn.agent.id);
    let mut lines = vec![
        "Team rules:".to_owned(),
        "- You are one member of a group chat. Work in your own session; only your reply is posted.".to_owned(),
        if is_deputy {
            "- You are the team manager: the user leads the team and you report to them. You hand work to members and hear their replies; you may go straight to any member, such as the one who raised a problem.".to_owned()
        } else {
            choices(manager, !paths.is_empty())
        },
        "- A task handed to you is Working on the board until you say otherwise. Right before your final answer call team_task_status: `done` only when all of it is finished and checked, `blocked` when something keeps you from finishing (say what), `working` when it is not finished yet. Your final answer is always posted to the team chat, so do not also send it with team_send.".to_owned(),
    ];
    if is_deputy {
        lines.push(format!("- You may hand work to any member. {HAND_OFF}"));
    } else if paths.is_empty() {
        lines.push("- There is no one you can hand work to, so do the work yourself.".to_owned());
    } else {
        lines.push(format!(
            "- You can hand work to:\n{}",
            paths
                .iter()
                .map(|path| format!("  - {path}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
        lines.push(format!("- For them you work like a manager: you choose who gets what, you are woken with their replies, and then you decide what comes next. {HAND_OFF}"));
    }
    if is_deputy {
        lines.push("- When the work has more than one piece, put all of it in To do before you hand anything out: one team_queue_add call, each card with everything a member needs. Here one card is one issue, fix or part. 14 issues are 14 cards: never put a list of issues on one card, and never make one card per member. It answers with the card numbers; then, in the same turn, hand out one card per free member with one team_send `tasks: [{ card: N, to: name }]`. The rest waits in To do. Members get nothing by themselves: each time one reports back you are woken, so give it its next card then, until To do is empty. Change waiting cards with team_queue_edit, team_queue_move (their order) and team_queue_remove.".to_owned());
        lines.push("- Work that is still needed but went wrong (the wrong member, a wrong text, stuck or failing): take the card back with one team_task_return call, which stops the member and can give the card new text, and a place in To do; then hand it out again with team_send. Work nobody should do any more, or the same work given to two: end the run with team_cancel and a one-sentence reason.".to_owned());
        lines.push("- To tell the user something they should notice, write `@user` in a team_send message. To ask for a decision that is theirs, call team_send with `ask`: one clear question and up to four answers they can pick, with what you recommend in the message. Their answer starts a new turn of yours. Until then handle the replies of members and go on with what does not depend on it. Members bring their questions to you; answer them yourself when you can.".to_owned());
        if turn.git_project {
            lines.push("- Say where each task you hand out or queue runs with `worktree`: `false` for work that changes no files, such as a review, a question or research, so the member works in the project folder; `true` for code changes on a branch of their own, such as work that ends in a pull request, or work that must check out another branch. Left out, the team's setting decides. On team_send it covers every task of that call, so send each kind of work in its own call.".to_owned());
        }
    }
    let when = if is_deputy {
        "Hand work out only when it is worth it: small or single tasks (reading the project, answering, a short look, a change to a few files) you do yourself; split work across members only when it is large and its parts can run at the same time. Never bring members in just to keep them busy."
    } else if paths.is_empty() {
        "Do the whole task yourself."
    } else {
        "Do your own part yourself and do not pass it on unfinished just to be rid of it. When it is done and the workflow has a next step for it (a link whose label fits), hand it on without waiting for the manager to send it there."
    };
    lines.push(format!("- {when}"));
    let tells = if is_deputy {
        ", or @all for every member. That only tells them: work you want done, also stopped work to go on with, goes out as a task for each member"
    } else {
        "; you may mention only the members you can talk to, and whoever asked you. A call that names anyone else is refused and nothing of it is posted"
    };
    lines.push(format!("- To tell members something (a question, a blocker, or finished work for the next step in the workflow), call the team_send tool: @name each member who should get it{tells}. Set `reply` to the id shown in front of the message you answer (such as #m4f2a9c) instead of quoting it."));
    lines.extend(
        [
            "- Team work lives on the team's board, never in project tasks or issues: do not use project task or issue tools for it. Work handed out with team_send becomes a card by itself. A card already waiting in To do goes out with team_send `tasks: [{ card: N, to: name }]`, all the cards handed out now in one call; each member gets the card's text and your message.",
            "- Every task is a card on the team's board (card #N in your task list). To hand on, retry or review the work of a card, name it in the task as `card #N`: one member holds a card at a time. Work several members do side by side, such as variants of one thing, is a card each; never name one card for all of them.",
            "- The board follows the chat: finished work you hand with `card #N` to someone who checks it (such as a reviewer) moves the card to Checking. A reviewer approves by answering without handing it on (the card is Done), or sends it back by handing `card #N` to whoever did it, with what to fix (Working again).",
            "- No greetings, thanks, acknowledgements or status pings, and never hand off just to confirm, say hello or report that you started.",
        ]
        .map(str::to_owned),
    );
    // A member decides where its result goes, so only the manager is told to answer whoever asks.
    let mut handed =
        "- When you hand work off, do not do it yourself in the same reply; just say whom you asked."
            .to_owned();
    if is_deputy {
        handed.push_str(" When someone asks you, reply to them with the result only.");
    }
    lines.push(handed);
    lines.join("\n")
}

/// A saved snapshot, or `None` for a key saved before snapshots were stored part by part.
fn parse_snapshot(key: Option<&str>) -> Option<Value> {
    let value = js_json::parse(key?)?;
    ["roster", "workflow", "mode"]
        .iter()
        .all(|part| value[part].is_string())
        .then_some(value)
}

const WORKFLOW_FORMAT: [&str; 6] = [
    "To design or change the team workflow, answer with one ```mermaid flowchart the team page can apply:",
    "- start with `flowchart LR`; give every member a node whose label is exactly its name, e.g. `kilo_code_3[\"Kilo Code 3\"]`",
    "- draw each link as an arrow with what it means on its label: `a -->|delegates| b`, `b -->|reports to| a`, `a -->|then| b` (b waits for a), `a <-->|talks| b`",
    "- add `on failure`, `on success` or `on approval` to a label for conditional paths, and `max N` to cap a loop, e.g. `qa -->|delegates on failure, max 3| dev`",
    "- add `%% prompt <node id>: <instruction>` comment lines for each member's role instructions",
    "Use only the members listed; a node with a new name adds a new member. The user leads from the team chat and is not a node.",
];

/// `worktreeRules`: how an agent in its own git worktree shares its work.
fn worktree_rules(manager: bool) -> String {
    [
        "Your workspace:",
        "- You work in your own git worktree, on your own branch, so teammates' edits never collide with yours. `git branch --show-current` names your branch; `git rev-parse --show-toplevel` gives your worktree's path.",
        "- Teammates do not see your files. Commit your work before you hand it on or report back, and say which branch it is on, so the next member can `git merge` it.",
        "- Work only in this worktree. Never create another worktree or clone (no `git worktree add`), and never remove one, even when a task says so: the app does both.",
        if manager {
            "- Members get their own worktrees and branches from the app too. Never tell them to create or remove worktrees; just hand out the work and ask for the branch in their reply."
        } else {
            "- The app keeps your worktree across tasks: when a task is done its branch stays, and your next task starts on a new branch in the same worktree. While you wait for a teammate you asked to report back, stay on the same branch, so your own commits are there to merge theirs into. Anything left uncommitted keeps the worktree as it is, so commit everything before you reply."
        },
    ]
    .join("\n")
}

/// `sharedFolderRules`: how a member in the project folder of a git project works there.
fn shared_folder_rules() -> String {
    [
        "Your workspace:",
        "- You work in the project folder, which the user and other members use too. Never switch branches, check out a pull request, stash, reset or clean there; read other branches with `git diff`, `git show <branch>:<file>` or `gh pr diff`.",
        "- If the task names another branch, do not run `git checkout` or `git switch`: work on the folder's current branch, or tell the manager you need a worktree first.",
        "- Commit only files you changed. If the task needs a branch of its own, say so in your reply instead of switching.",
    ]
    .join("\n")
}

/// `providerSwitchSummary`: a short recap for a new session after a provider switch.
pub fn provider_switch_summary(agent: &Agent, messages: &[Message]) -> String {
    let said: Vec<(&Message, String)> = messages
        .iter()
        .filter(|message| {
            message.visibility.as_deref() != Some("session")
                && matches!(message.role.as_str(), "user" | "agent")
        })
        .map(|message| (message, without_task_blocks(shown(&message.text))))
        .filter(|(_, text)| !text.is_empty())
        .collect();
    let mut lines = vec![
        "You are continuing this conversation in a new session because your provider changed."
            .to_owned(),
    ];
    if !said.is_empty() {
        lines.push("Summary of the conversation so far:".to_owned());
    }
    for (message, text) in &said[said.len().saturating_sub(6)..] {
        let who = if message.role == "user" {
            "User"
        } else if message.sender_id.as_ref() == Some(&agent.id) {
            &agent.name
        } else {
            "Teammate"
        };
        let more = if utf16_len(text) > 300 { "…" } else { "" };
        lines.push(format!("{who}: {}{more}", head(text, 300)));
    }
    lines.join("\n")
}

/// A turn's message under its label, after the replies that came in before it.
fn labelled(heading: Option<&str>, text: &str, replies: &str) -> String {
    let heading = heading.unwrap_or("Message from the user");
    join_parts([replies, &format!("{heading}:\n{text}")], "\n\n")
}

fn intro_role(agent: &Agent, after: &str) -> String {
    if agent.role.is_empty() {
        String::new()
    } else {
        format!(", {}{after}", agent.role)
    }
}

/// `standaloneTurnText`: what a standalone agent's session receives, and the guide key to keep.
pub fn standalone_turn_text(
    agent: &Agent,
    heading: Option<&str>,
    text: &str,
    first_turn: bool,
    carryover: Option<&str>,
    replies: &str,
) -> (String, Option<String>) {
    let message = labelled(heading, text, replies);
    let guide_key = agent.profile_id.as_ref().map(|id| format!("profile:{id}"));
    let guide = agent
        .profile_id
        .as_deref()
        .filter(|_| first_turn || agent.session_roster_key != guide_key)
        .map(agent_session_guide)
        .unwrap_or_default();
    if !first_turn {
        return (join_parts([guide, message], "\n\n"), guide_key);
    }
    let about = description(agent);
    let parts = [
        format!("You are @{}{}.", agent.name, intro_role(agent, "")),
        "The user writes to you from your chat. Reply with the answer they should see there."
            .to_owned(),
        labelled_unless_empty("Your part: ", &about),
        if js_trim(&agent.instructions).is_empty() {
            String::new()
        } else {
            format!("Your instructions:\n{}", agent.instructions)
        },
        guide,
        carryover.unwrap_or_default().to_owned(),
        message,
    ];
    (join_parts(parts, "\n\n"), guide_key)
}

fn labelled_unless_empty(label: &str, text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{label}{text}")
    }
}

/// `agentSessionGuide`: how a lone agent starts a work session as itself.
fn agent_session_guide(profile_id: &str) -> String {
    [
        "Work sessions: this chat is for talking with the user. For a task that changes or studies a project, start a work session as yourself instead of doing it here:",
        &format!("call `t3_thread_launch` with `agentProfile: \"{profile_id}\"`, a short `title`, and the full task in `message`. Omit `projectId` for this chat's project; for another, take its id from `t3_project_list`."),
        "After it returns, reply with one line saying what you started, ending with the `link` value from its result copied exactly; it is a Markdown link the user clicks to open the session. Answer questions and small requests here without a session.",
    ]
    .join(" ")
}

/// The member's last task is done and this turn runs on a new branch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewWorktree {
    pub path: String,
    pub branch: String,
    pub previous_branch: Option<String>,
    /// It worked in the shared project folder until now, so it never heard the worktree rules.
    pub from_shared_folder: bool,
}

/// One turn of a team member, for `team_turn_text`.
pub struct TeamTurn<'a> {
    pub agent: &'a Agent,
    pub group: &'a Group,
    /// Tasks whose runs the user or the manager stopped.
    pub stopped_task_ids: HashSet<String>,
    pub text: &'a str,
    pub first_turn: bool,
    /// What the message is, when it is not the user's.
    pub heading: Option<&'a str>,
    /// The session was started in its own git worktree.
    pub in_worktree: bool,
    /// The member's session was started in the project folder, shared with the team (git only).
    pub in_shared_folder: bool,
    pub git_project: bool,
    pub new_worktree: Option<NewWorktree>,
    /// The member's worktree is gone, and from this turn on it works in this project folder.
    pub moved_to_shared_folder: Option<&'a str>,
    /// A short recap when a provider switch moved the agent to a fresh session.
    pub carryover: Option<&'a str>,
    /// The session was compacted, so who it is and the team's rules are sent again in full.
    pub reintroduce: bool,
    /// Replies that came in since its last turn (`replies_block`).
    pub replies: &'a str,
}

/// `sessionTurnText`: what a member's session receives, and the snapshot of the team to keep with
/// it. The team is sent once; later turns carry only the parts that changed since.
pub fn team_turn_text(state: &State, turn: &TeamTurn) -> (String, String) {
    let TeamTurn { agent, group, .. } = turn;
    let message = labelled(turn.heading, turn.text, turn.replies);
    let team = snapshot(state, turn);
    let rules = rules_key(&team.rules);
    let roster_key = json!({
        "roster": team.roster,
        "workflow": team.workflow,
        "tasks": team.tasks,
        "mode": team.mode,
        "rules": rules,
        "instructions": team.instructions,
    })
    .to_string();
    // A member under a manager only hears who it can talk to, not the whole team.
    let whole_team = !team.workflow.is_empty();
    let workflow = if whole_team {
        format!("```mermaid\n{}\n```", team.workflow)
    } else {
        String::new()
    };
    if turn.first_turn || turn.reintroduce {
        let about = description(agent);
        let parts = [
            if turn.first_turn {
                String::new()
            } else {
                "[Your session was compacted. Here again is who you are and how your team works]".to_owned()
            },
            format!(
                "You are @{}{} in the team \"{}\".{}",
                agent.name,
                intro_role(agent, ","),
                group.name,
                labelled_unless_empty(" Your part: ", &about)
            ),
            "The user writes to you from the team chat. Reply with the answer they should see there.".to_owned(),
            if whole_team {
                format!("Team members:\n{}", team.roster)
            } else {
                format!("Who you can talk to:\n{}", team.roster)
            },
            team.tasks,
            labelled_unless_empty("Current team workflow:\n", &workflow),
            if whole_team {
                WORKFLOW_FORMAT.join("\n")
            } else {
                String::new()
            },
            team.mode,
            labelled_unless_empty(
                "Rules the user set for this team. Follow them in all your work:\n",
                &team.rules,
            ),
            if turn.in_worktree {
                worktree_rules(group.leads(&agent.id))
            } else if turn.in_shared_folder {
                shared_folder_rules()
            } else {
                String::new()
            },
            labelled_unless_empty("Your instructions:\n", &team.instructions),
            turn.carryover.unwrap_or_default().to_owned(),
            message,
        ];
        return (join_parts(parts, "\n\n"), roster_key);
    }

    let previous = parse_snapshot(agent.session_roster_key.as_deref());
    let before = |part: &str| previous.as_ref().and_then(|value| value[part].as_str());
    let same = |part: &str, now: &str| before(part) == Some(now);
    let or_none = |text: &str| if text.is_empty() { "(none)" } else { text }.to_owned();
    let mut changed: Vec<String> = Vec::new();
    if !same("roster", &team.roster) {
        let title = if whole_team {
            "Members now:"
        } else {
            "Who you can talk to now:"
        };
        changed.push(format!("{title}\n{}", team.roster));
    }
    if whole_team && !same("workflow", &team.workflow) {
        changed.push(format!("Workflow now:\n{workflow}"));
    }
    if before("tasks").unwrap_or_default() != team.tasks {
        changed.push(team.tasks);
    }
    if !same("mode", &team.mode) {
        changed.push(team.mode);
    }
    if before("rules").unwrap_or_default() != rules {
        changed.push(format!(
            "Rules the user set for this team now, replacing the earlier ones:\n{}",
            or_none(&team.rules)
        ));
    }
    // A key saved before instructions were part of it: the session has them.
    if before("instructions").is_some_and(|before| before != team.instructions) {
        changed.push(format!(
            "Your instructions now:\n{}",
            or_none(&team.instructions)
        ));
    }
    if let Some(new) = &turn.new_worktree {
        changed.push(new_worktree_text(new));
    }
    if let Some(folder) = turn.moved_to_shared_folder {
        changed.push(format!(
            "{}\n{}",
            format_args!("Your last task is done and your worktree was removed; its branch stays. You now work in the project folder at {folder}."),
            shared_folder_rules()
        ));
    }
    changed.retain(|part| !part.is_empty());
    // A session the harness compacted on its own must still know which member it is.
    let identity = format!("[You are @{} in the team \"{}\"]", agent.name, group.name);
    let text = if changed.is_empty() {
        if turn.replies.is_empty() {
            format!("{identity}\n{}", turn.text)
        } else {
            format!("{identity}\n\n{message}")
        }
    } else {
        format!(
            "{identity}\n\n[Team update]\n\n{}\n\n{message}",
            changed.join("\n\n")
        )
    };
    (text, roster_key)
}

fn new_worktree_text(new: &NewWorktree) -> String {
    let NewWorktree { path, branch, .. } = new;
    if new.from_shared_folder {
        return format!(
            "{}\n{}",
            format_args!(
                "Your last task is done. You now work in your own git worktree at {path}, on the new branch {branch}, started from what the project folder has checked out. Install dependencies there if the project needs them."
            ),
            worktree_rules(false)
        );
    }
    let previous = new
        .previous_branch
        .as_deref()
        .filter(|name| !name.is_empty());
    let of = previous.map(|name| format!(" {name}")).unwrap_or_default();
    let merge = previous
        .map(|name| {
            format!("Merge {name} into this branch if the new task builds on your last work.")
        })
        .unwrap_or_default();
    join_parts(
        [
            &format!(
                "Your last task is done and its branch{of} stays. You now work in the worktree at {path}, on the new branch {branch}, started from what the project folder has checked out."
            ),
            &merge,
            "Install dependencies there if the project needs them, and commit your work on this branch.",
        ],
        " ",
    )
}

/// `turnHeading`: who a session turn is from; `None` when it is the user's message.
pub fn turn_heading(
    from_name: Option<&str>,
    hidden: bool,
    message_id: Option<&str>,
) -> Option<String> {
    let reference = message_id
        .map(|id| format!(" (#{})", team_message_ref(id)))
        .unwrap_or_default();
    match from_name {
        Some(name) => Some(format!("Message from @{name} in the team chat{reference}")),
        None if hidden => Some("From the team chat".into()),
        None => message_id.map(|_| format!("Message in the team chat{reference}")),
    }
}

/// The members a member's links lead to next, and when, apart from `except`.
pub fn next_steps(state: &State, agent_id: &str, except: &[&str]) -> Vec<String> {
    next_step_members(state, agent_id, except)
        .into_iter()
        .map(|member| path_line(state, agent_id, member))
        .collect()
}

/// `handoffTurnText`: what a member's session is told when another agent asks it something.
/// `next_steps` are the members its links lead to, and `manager` the one it may report to.
pub fn handoff_turn_text(
    from: &Agent,
    is_manager: bool,
    task: &str,
    further_up: &[&Agent],
    message_id: &str,
    next_steps: &[String],
    manager: Option<&str>,
) -> String {
    let from = &from.name;
    let mut lines = vec![
        format!(
            "[#{} @{from}{} asked you in the team chat]",
            team_message_ref(message_id),
            if is_manager {
                ", the team manager,"
            } else {
                ""
            }
        ),
        task.to_owned(),
    ];
    let manager = manager.filter(|_| !is_manager);
    lines.push(if next_steps.is_empty() && manager.is_none() {
        format!("Reply to @{from} with the result only.")
    } else {
        let mut choices = Vec::new();
        if !next_steps.is_empty() {
            choices.push(format!(
                "hand it on with team_send (an `@name: what to do` line) to {}",
                next_steps.join("; or ")
            ));
        }
        if let Some(manager) = manager {
            choices.push(format!("report to @{manager} with team_send"));
        }
        format!("When it is done, you decide where it goes: {}; or answer @{from} with the result only. If you just answer, it goes to @{from}.", choices.join("; or "))
    });
    if !further_up.is_empty() {
        let names = at_names(further_up.iter().map(|member| &member.name));
        lines.push(format!("If the problem is in earlier work, you may go straight to someone further up this task: {names}."));
    }
    lines.join("\n")
}

/// `repliesBlock`: the replies that arrived since an agent's last turn, put before its message.
pub fn replies_block(replies: &[Reply]) -> String {
    if replies.is_empty() {
        return String::new();
    }
    let mut parts = vec!["[Replies to you in the team chat since your last turn]".to_owned()];
    parts.extend(replies.iter().map(|reply| {
        let reference = reply
            .message_id
            .as_deref()
            .map(|id| format!("#{} ", team_message_ref(id)))
            .unwrap_or_default();
        format!("{reference}@{}:\n{}", reply.from_name, js_trim(&reply.text))
    }));
    parts.join("\n\n")
}
