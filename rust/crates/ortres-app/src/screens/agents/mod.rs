//! The Agents page (`AgentsWorkspacePage.tsx`): the list of teams and agents, and the open
//! conversation with its tabs, panel and sessions. The folders beside this file draw those parts.

pub mod canvas;
pub mod chat;
mod columns;
mod confirm;
pub mod edit;
mod fields;
pub mod kit;
mod list;
pub mod member;
mod menus;
pub mod overview;
mod requests;
mod rows;
pub mod rules;
mod strings;
pub mod tasks;
pub mod team_edit;
pub mod team_settings;
mod toast;
pub mod workspace;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::columns::{Columns, Side};
use self::confirm::{Answer, Confirm};
use self::kit::{AvatarSize, Notice};
use self::list::Filter;
use self::strings as s;
use self::toast::PageToast;
use self::workspace::document::{self as document, Status, flag, list as items, some_text, text};
use self::workspace::{Conversation, PageEvent, Workspace, cards, edits};
use crate::live::Live;
use crate::shell::layout::RAIL_WIDTH;
use crate::shell::{Kept, Shell};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, SegmentedTab, SegmentedTabs, input,
};

pub const SCREEN_ID: &str = "A1";
pub const IMPLEMENTED: bool = true;

/// Below this window width the panel lies over the page instead of beside it.
const PANEL_BESIDE: Pixels = px(1280.);

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let route = shell.route();
    let asked = route
        .query_value("team")
        .map(Conversation::Team)
        .or_else(|| route.query_value("agent").map(Conversation::Agent));
    let workspace = Workspace::shared(cx);
    workspace.update(cx, |workspace, cx| workspace.select(asked, cx));
    shell.kept_view(SCREEN_ID, window, cx, |window, cx| {
        AgentsPage::new(workspace, window, cx)
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Chat,
    /// Only teams have it.
    Workflow,
    Tasks,
}

impl Tab {
    fn id(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Workflow => "workflow",
            Self::Tasks => "tasks",
        }
    }

    fn parse(id: &str) -> Self {
        match id {
            "workflow" => Self::Workflow,
            "tasks" => Self::Tasks,
            _ => Self::Chat,
        }
    }

    /// The tab a conversation shows when this one is picked.
    fn within(self, conversation: &Conversation) -> Self {
        match (self, conversation) {
            (Self::Workflow, Conversation::Agent(_)) => Self::Chat,
            (tab, _) => tab,
        }
    }
}

/// A lone agent's session in place of its chat.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AgentSession {
    New,
    Thread(String),
}

/// What the main place shows. Its view is kept until this changes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shown {
    Tab(Conversation, Tab),
    MemberSession(String, String),
    AgentSession(String, AgentSession),
}

pub struct AgentsPage {
    workspace: Entity<Workspace>,
    search: Entity<InputState>,
    filter: Filter,
    /// When each row was last opened, for the Unread filter.
    read_at: HashMap<String, String>,
    folded: HashSet<String>,
    expanded: HashSet<String>,
    deleted_open: bool,
    list_scroll: ScrollHandle,
    row_order: Vec<String>,
    row_focus: HashMap<String, FocusHandle>,
    selection: Option<Conversation>,
    tab: Tab,
    task_card: Option<u64>,
    member_session: Option<String>,
    agent_session: Option<AgentSession>,
    main: Option<(Shown, Option<AnyView>)>,
    overview: Option<(Conversation, Entity<overview::Overview>)>,
    details: Option<Entity<member::MemberWindow>>,
    designer: Option<Entity<canvas::designer::Designer>>,
    confirm: Option<Entity<Confirm>>,
    toast: Entity<PageToast>,
    tick: Option<Task<()>>,
    columns: Columns,
    /// Of this page when it was drawn last.
    page_width: f32,
    /// The panel is open beside the conversation, not over it.
    panel_beside: bool,
    saving: Option<Task<()>>,
    _follow: [Subscription; 4],
}

impl AgentsPage {
    pub fn new(workspace: Entity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = input::input_state(window, cx, s::SEARCH_AGENTS);
        let follow = [
            cx.observe_in(&workspace, window, |this, _, _, cx| {
                this.follow_selection(cx);
                cx.notify();
            }),
            cx.subscribe_in(&workspace, window, Self::on_event),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.observe_global::<Live>(|_, cx| cx.notify()),
        ];
        let selection = workspace.read(cx).selection().cloned();
        Self {
            workspace,
            search,
            filter: Filter::All,
            read_at: HashMap::new(),
            folded: HashSet::new(),
            expanded: HashSet::new(),
            deleted_open: false,
            list_scroll: ScrollHandle::new(),
            row_order: Vec::new(),
            row_focus: HashMap::new(),
            selection,
            tab: Tab::Chat,
            task_card: None,
            member_session: None,
            agent_session: None,
            main: None,
            overview: None,
            details: None,
            designer: None,
            confirm: None,
            toast: cx.new(|_| PageToast::default()),
            tick: None,
            columns: Columns::load(
                Live::get(cx).map_or(&Value::Null, |live| live.preferences().values()),
            ),
            page_width: f32::from(window.viewport_size().width) - RAIL_WIDTH,
            panel_beside: false,
            saving: None,
            _follow: follow,
        }
    }

    /// The page on the recorded workspace, with one conversation open, for pictures and tests.
    pub fn recorded(
        asked: Option<Conversation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let workspace = cx.new(|_| {
            let mut workspace = recorded_workspace();
            workspace.show(asked);
            workspace
        });
        Self::new(workspace, window, cx)
    }

    /// Opens the tab `id` and, with `panel`, the panel on the right.
    pub fn show(&mut self, id: &str, panel: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = Tab::parse(id);
        if panel {
            self.set_overview(true, window, cx);
        }
        cx.notify();
    }

    /// Opens the panel at one of its pages.
    pub fn show_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut overview::Overview, &mut Window, &mut Context<overview::Overview>),
    ) {
        self.set_overview(true, window, cx);
        if let Some((_, panel)) = &self.overview {
            panel.update(cx, |panel, cx| open(panel, window, cx));
        }
    }

    /// Opens the settings window of an agent at `tab`.
    pub fn show_member(
        &mut self,
        id: &str,
        tab: member::Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_details(id, window, cx);
        if let Some(details) = &self.details {
            details.update(cx, |details, cx| details.show(tab, cx));
        }
    }

    /// Opens the workflow designer with an agent picked, or its Mermaid code. The recorded team is
    /// working, which would lock it, so its runs are taken away first.
    pub fn show_designer(&mut self, mermaid: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(
                |doc| {
                    doc["tasks"] = json!([]);
                    doc["groupRequests"] = json!([]);
                    for agent in document::list_mut(doc, "agents").into_iter().flatten() {
                        agent["status"] = json!("idle");
                    }
                },
                cx,
            );
        });
        self.open_designer(window, cx);
        if let Some(designer) = &self.designer {
            designer.update(cx, |designer, cx| {
                designer.show_mermaid(mermaid, window, cx);
                designer
                    .board()
                    .update(cx, |board, cx| board.select_only(Some("leo"), cx));
            });
        }
    }

    /// Opens the session of a member, or of a lone agent: `thread`, or a new one.
    pub fn show_session(&mut self, id: &str, thread: Option<&str>, cx: &mut Context<Self>) {
        if self.team_of(id, cx).is_some() {
            self.member_session = Some(id.to_owned());
        } else {
            self.agent_session = Some(thread.map_or(AgentSession::New, |thread| {
                AgentSession::Thread(thread.to_owned())
            }));
        }
        cx.notify();
    }

    fn follow_selection(&mut self, cx: &mut Context<Self>) {
        let selection = self.workspace.read(cx).selection().cloned();
        if self.selection == selection {
            return;
        }
        // A session of a member opens together with its team.
        let keeps_member = matches!(
            (&selection, &self.member_session),
            (Some(Conversation::Team(team)), Some(member))
                if self.team_of(member, cx).as_deref() == Some(team)
        );
        if !keeps_member {
            self.member_session = None;
        }
        if self.agent_session.is_some() && !matches!(selection, Some(Conversation::Agent(_))) {
            self.agent_session = None;
        }
        if self.overview.is_some() && selection.is_none() {
            self.overview = None;
        }
        self.selection = selection;
    }

    fn team_of(&self, agent_id: &str, cx: &App) -> Option<String> {
        let workspace = self.workspace.read(cx);
        let agent = document::agent(workspace.doc(), agent_id)?;
        some_text(agent, "groupId").map(str::to_owned)
    }

    fn open(&mut self, conversation: Option<Conversation>, cx: &mut Context<Self>) {
        self.member_session = None;
        self.agent_session = None;
        self.tab = Tab::Chat;
        self.go(conversation, cx);
    }

    fn go(&mut self, conversation: Option<Conversation>, cx: &mut Context<Self>) {
        let path = conversation
            .as_ref()
            .map_or_else(|| "/agents".to_owned(), Conversation::path);
        self.workspace
            .update(cx, |workspace, cx| workspace.select(conversation, cx));
        self.follow_selection(cx);
        crate::shell::navigate(&path, cx);
        cx.notify();
    }

    fn open_member_session(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        let has_session = document::agent(self.workspace.read(cx).doc(), id)
            .is_some_and(|agent| some_text(agent, "threadId").is_some());
        let Some(team) = self.team_of(id, cx).filter(|_| has_session) else {
            return;
        };
        self.agent_session = None;
        self.member_session = Some(id.to_owned());
        self.go(Some(Conversation::Team(team)), cx);
    }

    fn open_agent_session(
        &mut self,
        id: &str,
        session: AgentSession,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.member_session = None;
        self.agent_session = Some(session);
        self.go(Some(Conversation::Agent(id.to_owned())), cx);
    }

    fn open_details(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.workspace.read(cx).can_edit() {
            return;
        }
        let workspace = self.workspace.clone();
        let id = id.to_owned();
        let details = cx.new(|cx| member::MemberWindow::new(workspace, id, window, cx));
        cx.subscribe(&details, |this, _, _: &member::Closed, cx| {
            this.details = None;
            cx.notify();
        })
        .detach();
        self.details = Some(details);
        cx.notify();
    }

    fn open_overview(&mut self, team_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.member_session = None;
        self.agent_session = None;
        self.go(Some(Conversation::Team(team_id.to_owned())), cx);
        self.set_overview(true, window, cx);
    }

    fn rename_team(&mut self, team_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_overview(team_id, window, cx);
        if let Some((_, overview)) = &self.overview {
            overview.update(cx, |overview, cx| overview.edit_team(window, cx));
        }
    }

    fn set_overview(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.overview = match (open, self.selection.clone()) {
            (true, Some(conversation)) => {
                let workspace = self.workspace.clone();
                let shown = conversation.clone();
                Some((
                    conversation,
                    cx.new(|cx| overview::Overview::new(workspace, shown, window, cx)),
                ))
            }
            _ => None,
        };
        cx.notify();
    }

    /// Opens the workflow designer. While the team works, it only shows the workflow.
    pub fn open_designer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Conversation::Team(team)) = self.selection.clone() else {
            return;
        };
        let workspace = self.workspace.clone();
        let designer = cx.new(|cx| canvas::designer::Designer::new(workspace, team, window, cx));
        cx.subscribe(&designer, |this, _, _: &canvas::designer::Closed, cx| {
            this.designer = None;
            cx.notify();
        })
        .detach();
        self.designer = Some(designer);
        cx.notify();
    }

    /// Asks, then ends the hour in which a deleted agent can come back.
    fn ask_delete_now(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let doc = self.workspace.read(cx).doc();
        let Some(entry) = document::by_id(document::list(doc, "deletedAgents"), id) else {
            return;
        };
        let title = s::with(s::DELETE_NOW_TITLE, "name", text(&entry["agent"], "name"));
        let confirm =
            cx.new(|cx| Confirm::new(title, s::DELETE_NOW_DETAIL, s::DELETE_NOW, window, cx));
        let id = id.to_owned();
        cx.subscribe(&confirm, move |this, _, answer: &Answer, cx| {
            this.confirm = None;
            if matches!(answer, Answer::Confirmed(_)) {
                this.workspace
                    .update(cx, |workspace, cx| workspace.end_agent_undo(&id, cx));
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }

    fn on_event(
        &mut self,
        _: &Entity<Workspace>,
        event: &PageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PageEvent::OpenDetails(id) => self.open_details(id, window, cx),
            PageEvent::OpenSession(id) => self.open_member_session(id, window, cx),
            PageEvent::CloseSession => {
                self.member_session = None;
                self.agent_session = None;
                self.tab = Tab::Chat;
            }
            PageEvent::OpenChat => {
                self.designer = None;
                self.tab = Tab::Chat;
            }
            PageEvent::EditRule(id) => {
                self.show_panel(window, cx, |panel, window, cx| {
                    panel.edit_rule(id, window, cx)
                });
            }
            PageEvent::CloseOverview => self.overview = None,
            PageEvent::OpenTasks => self.tab = Tab::Tasks,
            PageEvent::OpenTaskCard(number) => {
                self.member_session = None;
                self.tab = Tab::Tasks;
                self.task_card = Some(*number);
                self.main = None;
            }
            PageEvent::DesignWorkflow => {
                self.open_designer(window, cx);
            }
            PageEvent::OpenAgent(id) => self.open(Some(Conversation::Agent(id.clone())), cx),
            PageEvent::OpenThread(id) => {
                self.agent_session = Some(AgentSession::Thread(id.clone()));
            }
            PageEvent::Failed(title, why) => self.toast.update(cx, |toast, cx| {
                let why = Some(why.clone()).filter(|why| !why.is_empty());
                toast.fail(title.clone(), why, cx);
            }),
            PageEvent::Done(title, detail) => self.toast.update(cx, |toast, cx| {
                toast.done(title.clone(), detail.clone(), cx);
            }),
            PageEvent::StopBeforeMove(team) => {
                let (workspace, team) = (self.workspace.clone(), team.clone());
                self.toast.update(cx, |toast, cx| {
                    let stop = move |cx: &mut App| {
                        workspace.update(cx, |workspace, cx| workspace.stop_team(&team, cx));
                    };
                    toast.refuse(s::STOP_BEFORE_MOVE, s::STOP_ALL, stop, cx);
                });
            }
            PageEvent::RestoredAs(team, name) => {
                let (workspace, renamed) = (self.workspace.clone(), team.clone());
                self.toast.update(cx, |toast, cx| {
                    let rename = move |cx: &mut App| {
                        let event = PageEvent::RenameTeam(renamed.clone());
                        workspace.update(cx, |_, cx| cx.emit(event));
                    };
                    toast.offer(s::with(s::RESTORED_AS, "name", name), s::RENAME, rename, cx);
                });
                self.rename_team(team, window, cx);
            }
            PageEvent::AgentRestoredAs(name) => self.toast.update(cx, |toast, cx| {
                toast.done(s::with(s::RESTORED_AS, "name", name), String::new(), cx);
            }),
            PageEvent::RenameTeam(team) => self.rename_team(team, window, cx),
            PageEvent::Delete(conversation) => self.ask_delete(
                matches!(conversation, Conversation::Team(_)),
                conversation.id(),
                window,
                cx,
            ),
        }
        cx.notify();
    }

    fn ask_delete(&mut self, is_team: bool, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let found = if is_team {
            document::group(doc, id)
        } else {
            document::agent(doc, id)
        };
        let Some(name) = found.map(|it| text(it, "name").to_owned()) else {
            return;
        };
        if !workspace.can_edit() {
            return;
        }
        if !is_team && !edits::can_delete_agent(doc, id) {
            self.toast.update(cx, |toast, cx| {
                toast.fail(
                    s::with(s::CANNOT_KICK, "name", &name),
                    Some(s::CANNOT_KICK_DETAIL.into()),
                    cx,
                );
            });
            return;
        }
        let in_team = !is_team && found.is_some_and(|it| some_text(it, "groupId").is_some());
        let title = s::with(
            if in_team {
                s::KICK_TITLE
            } else {
                s::DELETE_TITLE
            },
            "name",
            &name,
        );
        let confirm = cx.new(|cx| {
            if is_team {
                Confirm::new(title, s::DELETE_TEAM_DETAIL, s::DELETE_TEAM, window, cx)
                    .choice(s::DELETE_TEAM_SESSIONS)
            } else if in_team {
                Confirm::new(title, s::KICK_DETAIL, s::REMOVE_FROM_TEAM, window, cx)
            } else {
                Confirm::new(title, s::DELETE_AGENT_DETAIL, s::CONFIRM, window, cx)
            }
        });
        let id = id.to_owned();
        cx.subscribe(&confirm, move |this, _, answer: &Answer, cx| {
            this.confirm = None;
            if let Answer::Confirmed(sessions) = answer {
                this.details = None;
                this.delete(is_team, &id, *sessions, cx);
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }

    fn delete(&mut self, is_team: bool, id: &str, sessions: bool, cx: &mut Context<Self>) {
        let open = self.selection.as_ref().map(Conversation::id) == Some(id);
        self.workspace.update(cx, |workspace, cx| {
            if is_team {
                let id = id.to_owned();
                workspace.edit(move |doc| edits::delete_group(doc, &id, sessions), cx);
            } else {
                workspace.delete_agent(id, cx);
            }
        });
        if self.member_session.as_deref() == Some(id) {
            self.member_session = None;
        }
        if open {
            self.open(None, cx);
        }
    }

    /// Draws the page again after `after`, for the times that count on it.
    fn tick(&mut self, after: Option<Duration>, cx: &mut Context<Self>) {
        self.tick = after.map(|after| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(after).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
        });
    }

    /// The view of the main place, made again only when another thing is shown there.
    fn main_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyView> {
        let conversation = self.selection.clone()?;
        let shown = match (&conversation, &self.member_session, &self.agent_session) {
            (Conversation::Team(team), Some(member), _) => {
                Shown::MemberSession(team.clone(), member.clone())
            }
            (Conversation::Agent(id), _, Some(session)) => {
                Shown::AgentSession(id.clone(), session.clone())
            }
            _ => {
                let tab = self.tab.within(&conversation);
                Shown::Tab(conversation, tab)
            }
        };
        if let Some((held, view)) = &self.main
            && *held == shown
        {
            return view.clone();
        }
        let workspace = &self.workspace;
        let view = match &shown {
            Shown::Tab(conversation, Tab::Chat) => chat::part(workspace, conversation, window, cx),
            Shown::Tab(Conversation::Team(team), Tab::Workflow) => {
                canvas::tab::part(workspace, team, cx)
            }
            Shown::Tab(Conversation::Agent(_), Tab::Workflow) => None,
            Shown::Tab(conversation, Tab::Tasks) => {
                tasks::part(workspace, conversation, self.task_card.take(), window, cx)
            }
            Shown::MemberSession(_, member) => {
                overview::session::member(workspace, member, window, cx)
            }
            Shown::AgentSession(agent, session) => {
                let thread = match session {
                    AgentSession::New => None,
                    AgentSession::Thread(id) => Some(id.as_str()),
                };
                overview::session::agent(workspace, agent, thread, window, cx)
            }
        };
        self.main = Some((shown, view.clone()));
        view
    }

    fn notices(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let workspace = self.workspace.read(cx);
        let read_only = !workspace.can_operate();
        let failed = workspace.save_error().cloned();
        let locked = workspace.locked().cloned();
        let mut notices = Vec::new();
        if read_only {
            notices.push(kit::read_only(theme));
        }
        if let Some(reason) = locked {
            let action = Button::new("agents-locked-dismiss")
                .label(s::DISMISS)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.dismiss_locked(cx));
                }))
                .into_any_element();
            notices.push(
                kit::notice(
                    Notice::Warning,
                    IconName::Lock,
                    s::WORKFLOW_UNDONE,
                    Some(reason),
                    Some(action),
                    theme,
                )
                .into_any_element(),
            );
        }
        if let Some(error) = failed {
            let action = Button::new("agents-retry-save")
                .label(s::RETRY_SAVING)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.retry_save(cx));
                }))
                .into_any_element();
            notices.push(
                kit::notice(
                    Notice::Error,
                    IconName::CircleAlert,
                    s::NOT_SAVED,
                    Some(error),
                    Some(action),
                    theme,
                )
                .into_any_element(),
            );
        }
        notices
    }

    fn landing(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let has_items = items(doc, "agents")
            .iter()
            .any(|agent| some_text(agent, "groupId").is_none())
            || items(doc, "groups")
                .iter()
                .any(|group| !document::is_deleted(group));
        let locked = !workspace.can_edit();
        let button = |id: &'static str, label, path: &'static str| {
            Button::new(id)
                .label(label)
                .size(ButtonSize::Sm)
                .disabled(locked)
                .on_click(move |_, _, cx| crate::shell::navigate(path, cx))
        };
        kit::centered(
            IconName::Bot,
            s::CREATE_YOUR_AGENT,
            Some(
                if has_items {
                    s::LANDING_HAS_ITEMS
                } else {
                    s::LANDING_EMPTY
                }
                .into(),
            ),
            theme,
        )
        .child(
            div()
                .mt_3()
                .max_w(px(384.))
                .flex()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .child(
                    button(
                        "agents-create",
                        s::CREATE_YOUR_AGENT,
                        "/agents/new?type=agent",
                    )
                    .icon(IconName::Bot),
                )
                .child(
                    button(
                        "agents-create-team",
                        s::CREATE_TEAM,
                        "/agents/new?type=team",
                    )
                    .icon(IconName::Users)
                    .variant(ButtonVariant::Outline),
                )
                .child(
                    button(
                        "agents-templates",
                        s::BROWSE_TEMPLATES,
                        "/agents/new?type=team&template=software-dev",
                    )
                    .variant(ButtonVariant::Ghost),
                ),
        )
    }

    /// Goes where the team's wait is answered: a question or an approval in the chat, a plan
    /// on the board, a failed member in the panel.
    fn answer_team(
        &mut self,
        asks: bool,
        proposes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if asks || proposes {
            self.member_session = None;
            self.tab = if asks { Tab::Chat } else { Tab::Tasks };
            cx.notify();
        } else {
            self.show_panel(window, cx, |panel, _, cx| panel.show_failed(true, cx));
        }
    }

    fn header(
        &mut self,
        conversation: &Conversation,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let can_edit = workspace.can_edit();
        let is_team = matches!(conversation, Conversation::Team(_));
        let id = conversation.id().to_owned();
        let shown = match conversation {
            Conversation::Team(id) => document::group(doc, id)?,
            Conversation::Agent(id) => document::agent(doc, id)?,
        };
        let members = document::members(doc, &id);
        let (status, failed, (asks, proposes), detail) = if is_team {
            let count = s::count(members.len(), "member");
            let has_workflow = items(doc, "edges").iter().any(|edge| {
                let inside = |end: &str| {
                    members
                        .iter()
                        .any(|member| text(member, "id") == text(edge, end))
                };
                inside("source") && inside("target")
            });
            (
                document::team_status(doc, &id),
                members
                    .iter()
                    .filter(|member| document::shown_status(doc, member) == Status::Failed)
                    .count(),
                (
                    members.iter().any(|member| workspace.waits_for_you(member)),
                    document::waits_for_approval(
                        doc,
                        members.iter().map(|member| text(member, "id")),
                    ),
                ),
                if has_workflow {
                    s::with(s::FOLLOWS_WORKFLOW, "members", &count)
                } else {
                    count
                },
            )
        } else {
            (
                document::shown_status(doc, shown),
                0,
                (workspace.waits_for_you(shown), false),
                rows::agent_subtitle(shown),
            )
        };
        let favorite = flag(shown, "favorite");
        let paused = flag(shown, "pausedByUser");
        let name = text(shown, "name").to_owned();
        let picture = kit::avatar(
            &name,
            text(shown, "color"),
            some_text(shown, "avatar"),
            AvatarSize::Md,
            is_team,
            theme,
        );
        let waiting = asks || proposes;
        let pill = kit::status_pill(status, failed, waiting, theme);
        let pill = if is_team && (failed > 0 || waiting) {
            kit::pressable("agents-status", theme)
                .rounded_full()
                .aria_label(if waiting {
                    s::SHOW_WAITING
                } else {
                    s::SHOW_FAILED
                })
                .child(pill)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.answer_team(asks, proposes, window, cx);
                }))
                .into_any_element()
        } else {
            pill.into_any_element()
        };
        let pinned = id.clone();
        Some(
            div()
                .flex_none()
                .min_h(px(44.))
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(theme.colors.border)
                .px(px(10.))
                .child(picture)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_sm()
                                        .line_height(px(20.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(name),
                                )
                                .child(
                                    KitButton::new("agents-pin")
                                        .ghost()
                                        .with_size(Size::XSmall)
                                        .icon(Icon::new(IconName::Pin).text_color(if favorite {
                                            theme.colors.primary
                                        } else {
                                            theme.colors.muted_foreground
                                        }))
                                        .toggled(favorite)
                                        .accessibility_label(if favorite {
                                            s::UNPIN
                                        } else {
                                            s::PIN
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_pin(is_team, &pinned, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(theme.typography.text_3xs)
                                .line_height(px(14.))
                                .text_color(theme.colors.muted_foreground)
                                .child(detail),
                        ),
                )
                .child(pill)
                .child(
                    IconButton::new("agents-panel", IconName::PanelRight)
                        .label(if is_team {
                            s::TEAM_PANEL
                        } else {
                            s::AGENT_DETAILS
                        })
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let open = this.overview.is_none();
                            this.set_overview(open, window, cx);
                        })),
                )
                .children((!is_team).then(|| agent_menu(id, paused, can_edit, cx))),
        )
    }

    fn tabs(&self, conversation: &Conversation, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let doc = self.workspace.read(cx).doc();
        let (chat, tasks) = match conversation {
            Conversation::Team(id) => (
                s::TEAM_CHAT,
                cards::board_tasks(&cards::team_tasks(doc, id)).len(),
            ),
            Conversation::Agent(id) => (
                s::CHAT,
                items(doc, "tasks")
                    .iter()
                    .filter(|task| text(task, "agentId") == id)
                    .count(),
            ),
        };
        let mut tabs = vec![SegmentedTab::new(Tab::Chat.id(), chat)];
        if matches!(conversation, Conversation::Team(_)) {
            tabs.push(SegmentedTab::new(Tab::Workflow.id(), s::WORKFLOW));
        }
        tabs.push(SegmentedTab::new(Tab::Tasks.id(), s::TASKS).badge(tasks.to_string()));
        let page = cx.weak_entity();
        div()
            .flex_none()
            .h(px(36.))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(theme.colors.border)
            .px_2()
            .child(
                SegmentedTabs::new("agents-tabs", tabs, self.tab.within(conversation).id())
                    .fit(true)
                    .compact()
                    .on_change(move |id, _, cx| {
                        let tab = Tab::parse(id);
                        let _ = page.update(cx, |page, cx| {
                            page.tab = tab;
                            cx.notify();
                        });
                    }),
            )
    }
}

fn agent_menu(
    id: String,
    paused: bool,
    can_edit: bool,
    cx: &mut Context<AgentsPage>,
) -> impl IntoElement {
    let page = cx.weak_entity();
    KitButton::new("agents-more")
        .ghost()
        .with_size(Size::Small)
        .icon(IconName::Ellipsis)
        .accessibility_label(s::MORE_ACTIONS)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let item = |icon, label, act: fn(&mut AgentsPage, &str, &mut Window, &mut Context<AgentsPage>)| {
                let (page, id) = (page.clone(), id.clone());
                PopupMenuItem::new(label)
                    .icon(icon)
                    .disabled(!can_edit)
                    .on_click(move |_, window, cx| {
                        let _ = page.update(cx, |page, cx| act(page, &id, window, cx));
                    })
            };
            let (icon, label) = if paused {
                (IconName::Play, s::RESUME)
            } else {
                (IconName::Pause, s::PAUSE)
            };
            menu.item(item(IconName::Bot, s::NEW_AGENT, |_, _, _, cx| {
                crate::shell::navigate("/agents/new?type=agent", cx);
            }))
            .item(item(IconName::Pencil, s::EDIT_AGENT, |page, id, window, cx| {
                page.open_details(id, window, cx);
            }))
            .item(item(icon, label, |page, id, _, cx| {
                let id = id.to_owned();
                page.workspace.update(cx, |workspace, cx| {
                    workspace.edit(
                        move |doc| edits::toggle(doc, "agents", &id, "pausedByUser"),
                        cx,
                    );
                });
            }))
            .item(item(IconName::Copy, s::DUPLICATE, |page, id, _, cx| {
                page.workspace.update(cx, |workspace, cx| {
                    let copy = document::agent(workspace.doc(), id).map(edits::copy_of_agent);
                    if let Some(copy) = copy {
                        workspace.edit(move |doc| edits::add_agent(doc, &copy), cx);
                    }
                });
            }))
            .separator()
            .item(item(IconName::Trash, s::DELETE, |page, id, window, cx| {
                page.ask_delete(false, id, window, cx);
            }))
        })
}

impl Kept for AgentsPage {
    fn revisit(&mut self, cx: &mut Context<Self>) {
        self.workspace.update(cx, Workspace::refresh);
    }
}

impl Render for AgentsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The shell selects while it draws, and GPUI tells no observer of a change made then.
        self.follow_selection(cx);
        let theme = Theme::installed(cx).clone();
        let page = div()
            .relative()
            .size_full()
            .flex()
            .overflow_hidden()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground);
        if let Some(state) = kit::without_workspace(&self.workspace, &theme, cx) {
            return page.child(state);
        }
        let conversation = self.selection.clone();
        if let Some(shown) = &conversation
            && self
                .overview
                .as_ref()
                .is_some_and(|(held, _)| held != shown)
        {
            self.set_overview(true, window, cx);
        }
        let mut main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .children(self.notices(&theme, cx));
        main = match &conversation {
            None => main.child(self.landing(&theme, cx)),
            Some(conversation) => {
                let in_session = self.member_session.is_some() || self.agent_session.is_some();
                let view = self.main_view(window, cx);
                main.when(self.agent_session.is_none(), |main| {
                    main.children(self.header(conversation, &theme, cx))
                })
                .when(!in_session, |main| {
                    main.child(self.tabs(conversation, &theme, cx))
                })
                .child(div().flex_1().min_h_0().flex().flex_col().children(view))
            }
        };
        let panel = self.overview.as_ref().map(|(_, view)| view.clone());
        let beside = window.viewport_size().width >= PANEL_BESIDE;
        self.panel_beside = beside && panel.is_some();
        let columns = self.columns.fit(self.page_width, self.panel_beside);
        let view = cx.weak_entity();
        let measure = canvas(
            move |bounds, _, cx| {
                let width = f32::from(bounds.size.width);
                cx.defer(move |cx| {
                    let _ = view.update(cx, |this, cx| {
                        if this.page_width != width {
                            this.page_width = width;
                            cx.notify();
                        }
                    });
                });
            },
            |_, (), _, _| {},
        );
        page.child(measure.absolute().size_full())
            .on_drag_move(cx.listener(|this, event, _, cx| this.drag_edge(event, cx)))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .h_full()
                    .w(px(columns.list))
                    .child(self.render_list(&theme, cx))
                    .child(self.edge(Side::List, &theme, cx)),
            )
            .child(main)
            .when_some(panel, |page, panel| {
                if beside {
                    return page.child(
                        div()
                            .relative()
                            .flex_none()
                            .h_full()
                            .w(px(columns.panel))
                            .child(panel)
                            .child(self.edge(Side::Panel, &theme, cx)),
                    );
                }
                page.child(
                    div()
                        .id("agents-panel-backdrop")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .aria_label(s::CLOSE_OVERVIEW)
                        .bg(theme.colors.foreground.opacity(0.1))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.overview = None;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(columns.panel))
                        .max_w_full()
                        .occlude()
                        .shadow_xl()
                        .child(panel),
                )
            })
            .children(self.details.clone())
            .children(self.designer.clone())
            .child(self.toast.clone())
            .children(self.confirm.clone())
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.overview.take().is_some() {
                    cx.notify();
                }
            }))
    }
}

/// The recorded workspace of the pictures and tests; its agents and work are made up.
pub fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_else(|_| json!({}))
}

pub fn recorded_workspace() -> Workspace {
    Workspace::recorded(&recorded())
}
