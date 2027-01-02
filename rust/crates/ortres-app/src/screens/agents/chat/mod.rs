//! The chat with a team, and the chat of an agent that is in no team (`TeamChat.tsx`).

mod commands;
mod foot;
mod log;
mod mermaid;
mod strings;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
mod words;

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Duration;

use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp,
};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::commands::Suggestion;
use super::confirm::{Answer, Confirm};
use super::kit;
use super::menus::{Place, TeamAccess};
use super::overview::session;
use super::requests::MemberRequests;
use super::strings::with;
use super::workspace::cards::board_cards;
use super::workspace::document::{self as document, some_text, text};
use super::workspace::messages::deadline;
use super::workspace::{Conversation, Moved, PageEvent, Workspace, runs};
use crate::live;
use crate::screens::add_project;
use crate::screens::thread::composer::state::preference;
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::timeline::clock::now_ms;
use crate::theme::Theme;
use crate::ui::input::input_state;
use strings as s;

pub const SCREEN_ID: &str = "A3";
pub const IMPLEMENTED: bool = true;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

pub fn part(
    workspace: &Entity<Workspace>,
    conversation: &Conversation,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyView> {
    let workspace = workspace.clone();
    Some(match conversation {
        Conversation::Team(_) => {
            let conversation = conversation.clone();
            cx.new(|cx| Chat::new(workspace, conversation, window, cx))
                .into()
        }
        Conversation::Agent(id) => {
            let id = id.clone();
            cx.new(|cx| AgentMain::new(workspace, id, window, cx))
                .into()
        }
    })
}

/// The main chat of a lone agent: its session once it has one, a first message before.
struct AgentMain {
    workspace: Entity<Workspace>,
    id: String,
    shown: Option<(Option<String>, AnyView)>,
    _workspace: Subscription,
}

impl AgentMain {
    fn new(
        workspace: Entity<Workspace>,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe_in(&workspace, window, |this, _, window, cx| {
            this.follow(window, cx);
        });
        let mut this = Self {
            workspace,
            id,
            shown: None,
            _workspace: follow,
        };
        this.follow(window, cx);
        this
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let thread = document::agent(self.workspace.read(cx).doc(), &self.id)
            .and_then(|agent| some_text(agent, "threadId"))
            .map(str::to_owned);
        if self.shown.as_ref().is_some_and(|(held, _)| *held == thread) {
            return;
        }
        let (workspace, id) = (self.workspace.clone(), self.id.clone());
        let view = match &thread {
            Some(thread) => session::main(workspace, id, thread.clone(), window, cx),
            None => {
                let conversation = Conversation::Agent(id);
                cx.new(|cx| Chat::new(workspace, conversation, window, cx))
                    .into()
            }
        };
        self.shown = Some((thread, view));
        cx.notify();
    }
}

impl Render for AgentMain {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let view = self.shown.as_ref().map(|(_, view)| view.clone());
        div().size_full().min_h_0().children(view)
    }
}

/// One line of the log: the place of its message, and of the one it answers when that is not
/// right above.
#[derive(Clone, Copy)]
struct Line {
    at: usize,
    quotes: Option<usize>,
}

/// The session of a member, open while the chat shows its step or its question.
struct Session {
    context: Entity<ThreadContext>,
    requests: Entity<MemberRequests>,
    _changes: Subscription,
}

struct TypedAnswer {
    input: Entity<InputState>,
    _sent: Subscription,
}

/// The provider, model and effort of an agent, and its access.
fn runs_with(agent: &Value) -> (Value, Value) {
    let model = ["providerInstanceId", "model", "effort"].map(|key| agent[key].clone());
    (json!(model), agent["executionMode"].clone())
}

/// What is typed at the caret.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Typed {
    Mention(Range<usize>),
    Command(Range<usize>),
}

pub struct Chat {
    workspace: Entity<Workspace>,
    conversation: Conversation,
    input: Entity<TextareaState>,
    rows: kit::Rows,
    lines: Vec<Line>,
    has_older: bool,
    unseen: usize,
    /// Where each card stands, and its title.
    cards: BTreeMap<u64, (&'static str, String)>,
    sessions: BTreeMap<String, Session>,
    /// What is typed for the manager's open questions, by message.
    answers: BTreeMap<String, TypedAnswer>,
    /// A folder that was just added, until the workspace knows its project and the team can move.
    added: Option<String>,
    /// How a lone agent ran when its chat opened.
    before: Option<(Value, Value)>,
    /// The member the picker chose, so two members with one name still route apart.
    picked: Option<String>,
    conflict: Option<String>,
    typed: Option<Typed>,
    suggestions: Vec<Suggestion>,
    highlight: usize,
    expanded: bool,
    busy: bool,
    confirm: Option<Entity<Confirm>>,
    access: Option<Entity<TeamAccess>>,
    /// Runs only while messages wait to be sent.
    countdown: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl Chat {
    fn new(
        workspace: Entity<Workspace>,
        conversation: Conversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = workspace.read(cx).draft(conversation.id()).to_owned();
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5));
        input.update(cx, |input, cx| input.set_value(draft, window, cx));
        let subscriptions = [
            cx.observe_in(&workspace, window, |this, _, window, cx| {
                this.follow(window, cx);
            }),
            cx.subscribe(&input, |this, _, event, cx| match event {
                InputEvent::Change => this.typed(cx),
                InputEvent::Blur => {
                    this.typed = None;
                    cx.notify();
                }
                _ => {}
            }),
        ];
        let access = match &conversation {
            Conversation::Team(team) => {
                let (workspace, team) = (workspace.clone(), team.clone());
                Some(cx.new(|cx| TeamAccess::new(workspace, team, Place::Bar, cx)))
            }
            Conversation::Agent(_) => None,
        };
        let before = match &conversation {
            Conversation::Team(_) => None,
            Conversation::Agent(id) => document::agent(workspace.read(cx).doc(), id).map(runs_with),
        };
        let rows = kit::Rows::new(ListAlignment::Bottom);
        rows.state.set_follow_mode(FollowMode::Tail);
        let view = cx.weak_entity();
        rows.state.set_scroll_handler(move |event, _, cx| {
            let _ = view.update(cx, |this, cx| {
                if event.is_following_tail && this.unseen > 0 {
                    this.unseen = 0;
                }
                if event.visible_range.start == 0 && event.is_scrolled && !event.is_following_tail {
                    this.load_older(cx);
                }
                cx.notify();
            });
        });
        let mut this = Self {
            workspace,
            conversation,
            input,
            rows,
            lines: Vec::new(),
            has_older: false,
            unseen: 0,
            cards: BTreeMap::new(),
            sessions: BTreeMap::new(),
            answers: BTreeMap::new(),
            added: None,
            before,
            picked: None,
            conflict: None,
            typed: None,
            suggestions: Vec::new(),
            highlight: 0,
            expanded: false,
            busy: false,
            confirm: None,
            access,
            countdown: None,
            _subscriptions: subscriptions,
        };
        this.follow(window, cx);
        this
    }

    /// The group of a team's chat.
    fn group<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        match &self.conversation {
            Conversation::Team(id) => document::group(doc, id),
            Conversation::Agent(_) => None,
        }
    }

    fn members<'a>(&self, doc: &'a Value) -> Vec<&'a Value> {
        match &self.conversation {
            Conversation::Team(id) => document::members(doc, id),
            Conversation::Agent(id) => document::agent(doc, id).into_iter().collect(),
        }
    }

    /// Who gets a message that mentions nobody.
    fn leader<'a>(&self, doc: &'a Value) -> Option<&'a Value> {
        let members = self.members(doc);
        match self.group(doc) {
            Some(group) => document::leader(group, &members),
            None => members.first().copied(),
        }
    }

    /// Takes the messages, cards and running sessions as the workspace has them now.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let id = self.conversation.id();
        let messages = workspace.messages(id);
        let shown = words::shown_messages(&messages);
        let mut places: BTreeMap<&str, usize> = BTreeMap::new();
        let mut above = None;
        let mut ids = Vec::with_capacity(shown.len() + 1);
        let mut lines = Vec::with_capacity(shown.len() + 1);
        for (at, message) in shown {
            let quotes = some_text(message, "replyToId")
                .filter(|to| above != Some(*to))
                .and_then(|to| places.get(to).copied());
            lines.push(Line { at, quotes });
            above = some_text(message, "id");
            places.insert(text(message, "id"), at);
            ids.push(text(message, "id").to_owned());
        }
        // Only new messages under the last one count; an older page is not new.
        let last = self
            .lines
            .last()
            .and_then(|_| self.rows.last())
            .and_then(|last| ids.iter().rposition(|id| id == last));
        let added = last.map_or(0, |last| ids.len() - 1 - last);
        let own = messages
            .last()
            .is_some_and(|message| text(message, "role") == "user");
        let has_older = workspace.has_older(id);
        let cards = match &self.conversation {
            Conversation::Team(team) => board_cards(doc, team)
                .into_values()
                .map(|card| {
                    let stage = super::tasks::column(card.stage);
                    (card.number, (stage, card.title.to_owned()))
                })
                .collect(),
            Conversation::Agent(_) => BTreeMap::new(),
        };
        let mut threads: Vec<(String, String)> = Vec::new();
        if let Some(group) = self.group(doc) {
            let running = runs::working(doc, group);
            threads.extend(
                (running.iter())
                    .map(|run| (run.thread.to_owned(), text(run.agent, "id").to_owned())),
            );
            let waiting = self
                .members(doc)
                .into_iter()
                .filter(|member| workspace.waits_for_you(member));
            threads.extend(waiting.map(|member| {
                let id = |key| text(member, key).to_owned();
                (id("threadId"), id("id"))
            }));
        }
        // The app that runs the team knows the messages of the document; older pages are only read.
        let asking: Vec<String> = match &self.conversation {
            Conversation::Team(team) => document::messages(doc, team)
                .iter()
                .filter(|message| document::is_asking(message))
                .map(|message| text(message, "id").to_owned())
                .collect(),
            Conversation::Agent(_) => Vec::new(),
        };
        let ends_at = self.group(doc).and_then(|group| deadline(doc, group));
        if has_older {
            ids.insert(0, "older".to_owned());
        }
        self.lines = lines;
        self.has_older = has_older;
        self.cards = cards;
        self.rows.follow(ids);
        if added > 0 && own {
            self.rows.state.scroll_to_end();
            self.unseen = 0;
        } else if added > 0 && !self.rows.state.is_following_tail() {
            self.unseen += added;
        }
        self.sessions
            .retain(|thread, _| threads.iter().any(|(held, _)| held == thread));
        for (thread, agent) in threads {
            if self.sessions.contains_key(&thread) {
                continue;
            }
            let context = session::thread_context(&thread, cx);
            let (workspace, watched) = (self.workspace.clone(), context.clone());
            let requests = cx.new(|cx| MemberRequests::new(workspace, watched, agent, window, cx));
            let changes = cx.observe(&context, |_, _, cx| cx.notify());
            self.sessions.insert(
                thread,
                Session {
                    context,
                    requests,
                    _changes: changes,
                },
            );
        }
        self.answers.retain(|id, _| asking.contains(id));
        for id in asking {
            if self.answers.contains_key(&id) {
                continue;
            }
            let input = input_state(window, cx, s::WRITE_AN_ANSWER);
            let asked = id.clone();
            let sent = cx.subscribe(&input, move |this, _, event, cx| match event {
                InputEvent::PressEnter { .. } => this.send_answer(&asked, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            });
            self.answers.insert(id, TypedAnswer { input, _sent: sent });
        }
        self.count_down(ends_at, cx);
        if self.typed.is_some() {
            self.suggest(cx);
            self.highlight = self.highlight.min(self.suggestions.len().saturating_sub(1));
        }
        let projects = self.workspace.read(cx).projects();
        let is_known = |id: &String| projects.iter().any(|project| project.id == *id);
        if self.added.as_ref().is_some_and(is_known)
            && let Some(project) = self.added.take()
        {
            self.ask_move(&project, window, cx);
        }
        cx.notify();
    }

    /// Sends what was typed for a question of the manager.
    fn send_answer(&mut self, message: &str, cx: &mut Context<Self>) {
        let Some(typed) = self.answers.get(message) else {
            return;
        };
        let words = typed.input.read(cx).value().trim().to_owned();
        if !words.is_empty() {
            self.answer_question(message, Some(&words), cx);
        }
    }

    fn answer_question(&mut self, message: &str, answer: Option<&str>, cx: &mut Context<Self>) {
        let team = self.conversation.id().to_owned();
        self.workspace.update(cx, |workspace, cx| {
            workspace.answer_question(&team, message, answer, cx);
        });
    }

    fn load_older(&mut self, cx: &mut Context<Self>) {
        let id = self.conversation.id().to_owned();
        self.workspace
            .update(cx, |workspace, cx| workspace.load_older(&id, cx));
    }

    /// Lets the user add a folder, then asks to take the team there.
    fn add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let handle = window.window_handle();
        let added = move |project: &str, cx: &mut App| {
            let (view, project) = (view.clone(), project.to_owned());
            // The dialog is still being updated when it hands the project over.
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let open = this.workspace.read(cx).project().map(|it| it.id.as_str());
                        if open != Some(project.as_str()) {
                            this.added = Some(project);
                            this.follow(window, cx);
                        }
                    });
                });
            });
        };
        add_project::open_for(added, window, cx);
    }

    fn count_down(&mut self, ends_at: Option<i64>, cx: &mut Context<Self>) {
        self.countdown = ends_at.filter(|at| *at > now_ms()).map(|at| {
            cx.spawn(async move |this, cx| {
                while at > now_ms() {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
    }

    fn draft(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    /// Reads what is at the caret after each change of the box.
    fn typed(&mut self, cx: &mut Context<Self>) {
        let draft = self.draft(cx);
        let caret = self.input.read(cx).cursor();
        let id = self.conversation.id().to_owned();
        self.workspace
            .update(cx, |workspace, _| workspace.keep_draft(&id, &draft));
        let doc = self.workspace.read(cx).doc();
        let can_mention = self.leader(doc).is_none();
        let members = self.members(doc);
        // Editing away from the picked member forgets the pick.
        let to = words::route(&draft, &members, self.picked.as_deref());
        if to.map(|member| text(member, "id")) != self.picked.as_deref() {
            self.picked = None;
        }
        self.conflict = None;
        self.highlight = 0;
        let was_command = matches!(self.typed, Some(Typed::Command(_)));
        self.typed = words::typed_mention(&draft, caret)
            .filter(|_| can_mention)
            .map(Typed::Mention)
            .or_else(|| commands::typed(&draft, caret).map(Typed::Command));
        if !was_command && matches!(self.typed, Some(Typed::Command(_))) {
            self.scan_commands(cx);
        }
        self.suggest(cx);
        cx.notify();
    }

    /// Has the server look for the agent's skills and commands again. What it finds arrives with
    /// its config, and until then the list offers what is known.
    fn scan_commands(&self, cx: &mut Context<Self>) {
        let root = self.workspace.read(cx).project().map(|it| it.root.clone());
        let provider = self
            .target(cx)
            .map(|agent| text(agent, "providerInstanceId").to_owned());
        if let (Some(root), Some(provider)) = (root, provider) {
            live::run(
                cx,
                |data| async move {
                    let commands = data.thread_commands()?;
                    Ok(commands.refresh_provider(&provider, &root).await)
                },
                |_, _, _| {},
            );
        }
    }

    /// What the open list offers for the text at the caret.
    fn suggest(&mut self, cx: &App) {
        let draft = self.draft(cx);
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let shows_skills = preference(cx, "showSkillsInSlashMenu") != Some(&Value::Bool(false));
        self.suggestions = match &self.typed {
            None => Vec::new(),
            Some(Typed::Mention(range)) => {
                let query = draft.get(range.start + 1..range.end).unwrap_or_default();
                words::candidates(&self.members(doc), query)
                    .into_iter()
                    .map(Suggestion::member)
                    .collect()
            }
            Some(Typed::Command(range)) => {
                let query = draft.get(range.start + 1..range.end).unwrap_or_default();
                self.target(cx)
                    .and_then(|agent| commands::of(workspace, agent, query, shows_skills))
                    .unwrap_or_default()
            }
        };
    }

    /// The member whose commands the box offers, and who gets the message.
    fn target<'a>(&self, cx: &'a App) -> Option<&'a Value> {
        let doc = self.workspace.read(cx).doc();
        self.leader(doc).or_else(|| {
            let members = self.members(doc);
            words::route(&self.draft(cx), &members, self.picked.as_deref())
        })
    }

    fn accept(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picked) = self.suggestions.get(index).cloned() else {
            return;
        };
        let draft = self.draft(cx);
        let range = match self.typed.take() {
            Some(Typed::Mention(range)) => {
                let doc = self.workspace.read(cx).doc();
                let members = self.members(doc);
                // The name being typed can already be a whole one; it is not a second mention.
                let rest = format!("{}{}", &draft[..range.start], &draft[range.end..]);
                if let Some(held) = words::route(&rest, &members, self.picked.as_deref()) {
                    let words = if picked.member.as_deref() == Some(text(held, "id")) {
                        s::ALREADY_TAGGED
                    } else {
                        s::ONE_AGENT
                    };
                    self.conflict = Some(with(words, "name", text(held, "name")));
                    cx.notify();
                    return;
                }
                range
            }
            Some(Typed::Command(range)) => range,
            None => return,
        };
        // One space follows, not two.
        let has_space = draft[range.end..].starts_with(' ');
        let words = if has_space {
            picked.insert.clone()
        } else {
            format!("{} ", picked.insert)
        };
        let caret = range.start + picked.insert.len() + 1;
        self.input.update(cx, |input, cx| {
            input.set_selected_range(range, cx);
            input.replace(words, window, cx);
            input.set_selected_range(caret..caret, cx);
            input.focus(window, cx);
        });
        // The change of the box is read before this, and would forget the pick.
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = view.update(cx, |this, cx| {
                this.typed = None;
                this.picked = picked.member;
                cx.notify();
            });
        });
        cx.notify();
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let words = self.draft(cx).trim().to_owned();
        let workspace = self.workspace.read(cx);
        if words.is_empty() || self.busy || !workspace.can_edit() {
            return;
        }
        let doc = workspace.doc();
        let to = match (self.leader(doc), &self.conversation) {
            (Some(leader), _) => Some((text(leader, "id").to_owned(), words.clone())),
            (None, _) => self.target(cx).map(|member| {
                let words = words::without_leading_mention(&words, text(member, "name"));
                (text(member, "id").to_owned(), words)
            }),
        };
        match self.conversation.clone() {
            Conversation::Team(team) => self.workspace.update(cx, |workspace, cx| {
                let (to, words) = match to {
                    Some((to, words)) => (Some(to), words),
                    None => (None, words),
                };
                workspace.post(&team, to, words, cx);
            }),
            Conversation::Agent(id) => {
                // The message stays in the box until the session has it.
                self.start(id, words, window, cx);
                return;
            }
        }
        self.clear(window, cx);
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        let id = self.conversation.id().to_owned();
        self.workspace
            .update(cx, |workspace, _| workspace.keep_draft(&id, ""));
        self.typed = None;
        self.picked = None;
        self.conflict = None;
        cx.notify();
    }

    /// Starts the session of a lone agent with its first message.
    fn start(&mut self, id: String, words: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.workspace.read(cx).project().map(|it| it.id.clone()) else {
            return;
        };
        self.busy = true;
        cx.notify();
        let view = cx.weak_entity();
        let handle = window.window_handle();
        self.workspace.update(cx, |workspace, cx| {
            let held = cx.weak_entity();
            let agent = document::agent(workspace.doc(), &id);
            let name = agent.map(|agent| text(agent, "name").to_owned());
            let provider = agent.map(|agent| agent["providerInstanceId"].clone());
            let agent_id = id.clone();
            let started = move |answer: Result<String, String>, cx: &mut App| {
                // The caller still holds the workspace while it hands over the answer.
                cx.defer(move |cx| {
                    let is_done = answer.is_ok();
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.busy = false;
                            if is_done {
                                this.clear(window, cx);
                            }
                            cx.notify();
                        });
                    });
                    let _ = held.update(cx, |workspace, cx| match answer {
                        Ok(thread) => {
                            let patch = json!({
                                "threadId": thread,
                                "sessionProviderInstanceId": provider,
                            });
                            workspace.update_agent(&agent_id, patch, cx);
                        }
                        Err(error) => {
                            let name = name.unwrap_or_default();
                            let title = with(s::NOT_STARTED, "name", &name);
                            cx.emit(PageEvent::Failed(title, error));
                        }
                    });
                });
            };
            workspace.start_session(&id, project, words, started, cx);
        });
    }

    fn emit(&self, event: PageEvent, cx: &mut Context<Self>) {
        self.workspace.update(cx, |_, cx| cx.emit(event));
    }

    fn ask(
        &mut self,
        confirm: Entity<Confirm>,
        cx: &mut Context<Self>,
        done: impl Fn(&mut Self, &Answer, &mut Context<Self>) + 'static,
    ) {
        cx.subscribe(&confirm, move |this, _, answer: &Answer, cx| {
            this.confirm = None;
            done(this, answer, cx);
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }

    /// Asks, then takes the team to another project.
    fn ask_move(&mut self, to: &str, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let Conversation::Team(team) = self.conversation.clone() else {
            return;
        };
        let Some(project) = workspace.projects().iter().find(|it| it.id == to).cloned() else {
            return;
        };
        let name = document::group(workspace.doc(), &team)
            .map(|group| text(group, "name").to_owned())
            .unwrap_or_default();
        let title = with(s::MOVE, "team", &name);
        let title = with(&title, "project", &project.title);
        let title = with(&title, "path", &project.root);
        let confirm = cx.new(|cx| Confirm::new(title, "", s::CONFIRM, window, cx).harmless());
        self.ask(confirm, cx, move |this, answer, cx| {
            if !matches!(answer, Answer::Confirmed(_)) {
                return;
            }
            let (team, to) = (team.clone(), project.id.clone());
            this.workspace.update(cx, |workspace, cx| {
                let moved = team.clone();
                let goes = to.clone();
                workspace.move_team(
                    &team,
                    &to,
                    move |workspace, answer, cx| match answer {
                        Moved::Done => {
                            workspace.select_project(&goes, cx);
                            workspace.select(Some(Conversation::Team(moved)), cx);
                        }
                        Moved::Running => cx.emit(PageEvent::StopBeforeMove(moved)),
                        Moved::Failed => {
                            cx.emit(PageEvent::Failed(s::NOT_MOVED.to_owned(), String::new()))
                        }
                    },
                    cx,
                );
            });
        });
    }

    fn enter(&mut self, enter: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        // Enter also ends a word that an input method still writes.
        if self.input.read(cx).is_composing() || enter.shift {
            return;
        }
        cx.stop_propagation();
        if self.suggestions.is_empty() || self.typed.is_none() {
            self.send(window, cx);
        } else {
            self.accept(self.highlight, window, cx);
        }
    }

    fn arrow(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.suggestions.len();
        if self.typed.is_none() || count == 0 || self.input.read(cx).is_composing() {
            return;
        }
        cx.stop_propagation();
        self.highlight = (self.highlight + if down { 1 } else { count - 1 }) % count;
        cx.notify();
    }

    fn escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        if self.typed.take().is_some() {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.typed.is_none() || self.suggestions.is_empty() {
            window.focus_next(cx);
        } else {
            self.accept(self.highlight, window, cx);
        }
    }

    fn field(&self, label: &'static str, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .text_xs()
            .capture_action(cx.listener(Self::enter))
            .capture_action(cx.listener(Self::escape))
            .capture_action(cx.listener(Self::tab))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.arrow(false, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.arrow(true, cx)))
            .child(
                Textarea::new(&self.input)
                    // Keep an empty composer at button height while the text view settles.
                    .when(self.draft(cx).is_empty(), |input| input.h(px(28.)))
                    .appearance(false)
                    .bordered(false)
                    .text_xs()
                    .disabled(!self.workspace.read(cx).can_edit())
                    .aria_label(label),
            )
    }
}

impl Render for Chat {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(self.draw_log(&theme, cx))
            .child(self.draw_foot(&theme, window, cx))
            .children(self.confirm.clone())
    }
}
