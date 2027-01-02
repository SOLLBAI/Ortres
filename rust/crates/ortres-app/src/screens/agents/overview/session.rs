//! The sessions on the Agents page: one of a team member, which can only be watched
//! (`TeamSessionPane.tsx`), and one with a lone agent (`AgentSessionPane.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::date_parse::date_parse;
use serde_json::Value;

use super::super::fields::controls::Block;
use super::super::kit::{self, AvatarSize};
use super::super::menus::{self, Entry, Pick, Place};
use super::super::requests::MemberRequests;
use super::super::strings::with;
use super::super::workspace::document::{
    self as document, Status, list, shown_status, some_text, text,
};
use super::super::workspace::providers::model_label;
use super::super::workspace::{PageEvent, Workspace, runs};
use super::strings as s;
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::timeline::clock::Clock;
use crate::screens::thread::{banners, composer, queue, requests, timeline};
use crate::shell::route::Route;
use crate::theme::Theme;
use crate::ui::stop_icon;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

pub fn member(
    workspace: &Entity<Workspace>,
    id: &str,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyView> {
    let (workspace, id) = (workspace.clone(), id.to_owned());
    let view = cx.new(|cx| MemberSession::new(workspace, id, window, cx));
    Some(view.into())
}

/// A session of a lone agent, or the form that starts one.
pub fn agent(
    workspace: &Entity<Workspace>,
    id: &str,
    thread: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyView> {
    let (workspace, id) = (workspace.clone(), id.to_owned());
    Some(match thread {
        Some(thread) => {
            let thread = thread.to_owned();
            cx.new(|cx| AgentChat::new(workspace, id, thread, false, window, cx))
                .into()
        }
        None => cx
            .new(|cx| NewSession::new(workspace, id, window, cx))
            .into(),
    })
}

/// The main chat of a lone agent, once it has a session.
pub fn main(
    workspace: Entity<Workspace>,
    id: String,
    thread: String,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    cx.new(|cx| AgentChat::new(workspace, id, thread, true, window, cx))
        .into()
}

/// The Agents page works with the local server only.
pub fn thread_context(thread: &str, cx: &mut App) -> Entity<ThreadContext> {
    let route = Route::parse(&format!("/local/{thread}"));
    cx.new(|cx| ThreadContext::new(&route, cx))
}

fn ended(session: &Value) -> String {
    date_parse(text(session, "endedAt"))
        .map(|ms| Clock::new("").short_date(ms))
        .unwrap_or_default()
}

/// The first line of a task, cut short for the menu of sessions.
fn short_task(task: &str) -> String {
    let line = task.trim().lines().next().unwrap_or_default();
    if line.chars().count() > 60 {
        format!("{}…", line.chars().take(59).collect::<String>())
    } else if line.is_empty() {
        s::EARLIER_SESSION.to_owned()
    } else {
        line.to_owned()
    }
}

/// The sessions a member left for new ones, the newest first.
pub fn past_sessions(agent: &Value) -> Vec<&Value> {
    let mut sessions: Vec<&Value> = list(agent, "pastSessions").iter().collect();
    sessions.sort_by(|a, b| text(b, "endedAt").cmp(text(a, "endedAt")));
    sessions
}

struct Watched {
    thread: String,
    timeline: Option<AnyView>,
    requests: Entity<MemberRequests>,
}

impl Watched {
    fn new(
        workspace: &Entity<Workspace>,
        agent: &str,
        thread: String,
        open_subagent: timeline::OpenSubagent,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let context = thread_context(&thread, cx);
        let (workspace, agent) = (workspace.clone(), agent.to_owned());
        let watched = context.clone();
        Self {
            timeline: Some(timeline::watched(&context, open_subagent, window, cx)),
            requests: cx.new(|cx| MemberRequests::new(workspace, watched, agent, window, cx)),
            thread,
        }
    }
}

pub struct MemberSession {
    workspace: Entity<Workspace>,
    id: String,
    /// The thread of the earlier session that is open; `None` is the current one.
    past: Option<String>,
    watched: Option<Watched>,
    children: Vec<(String, AnyView)>,
    _workspace: Subscription,
}

impl MemberSession {
    fn new(
        workspace: Entity<Workspace>,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe_in(&workspace, window, |this, _, window, cx| {
            this.watch(window, cx);
            cx.notify();
        });
        let mut this = Self {
            workspace,
            id,
            past: None,
            watched: None,
            children: Vec::new(),
            _workspace: follow,
        };
        this.watch(window, cx);
        this
    }

    /// Opens the thread that the pane shows, when that is another one than before.
    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = document::agent(self.workspace.read(cx).doc(), &self.id) else {
            return;
        };
        if !past_sessions(agent)
            .iter()
            .any(|session| some_text(session, "threadId") == self.past.as_deref())
        {
            self.past = None;
        }
        let thread = self
            .past
            .clone()
            .or_else(|| some_text(agent, "threadId").map(str::to_owned));
        if self.watched.as_ref().map(|watched| &watched.thread) != thread.as_ref() {
            self.children.clear();
            let open = Self::subagent_opener(cx);
            self.watched = thread
                .map(|thread| Watched::new(&self.workspace, &self.id, thread, open, window, cx));
        }
    }

    fn subagent_opener(cx: &Context<Self>) -> timeline::OpenSubagent {
        let parent = cx.weak_entity();
        std::rc::Rc::new(move |thread, window, cx| {
            let _ = parent.update(cx, |this, cx| {
                if this
                    .watched
                    .as_ref()
                    .is_some_and(|root| root.thread == thread)
                {
                    this.children.clear();
                } else if let Some(at) = this.children.iter().position(|(id, _)| id == thread) {
                    this.children.truncate(at + 1);
                } else {
                    let context = thread_context(thread, cx);
                    let view = timeline::watched(&context, Self::subagent_opener(cx), window, cx);
                    this.children.push((thread.to_owned(), view));
                }
                cx.notify();
            });
        })
    }

    fn open_past(&mut self, thread: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.past = thread;
        self.watch(window, cx);
        cx.notify();
    }

    fn back(&self, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |_, cx| cx.emit(PageEvent::CloseSession));
    }

    fn sessions_menu(&self, agent: &Value, cx: &Context<Self>) -> Option<impl IntoElement> {
        let entries: Vec<(Option<String>, String, String)> = past_sessions(agent)
            .into_iter()
            .map(|session| {
                (
                    some_text(session, "threadId").map(str::to_owned),
                    short_task(text(session, "task")),
                    ended(session),
                )
            })
            .collect();
        if entries.is_empty() {
            return None;
        }
        let view = cx.weak_entity();
        let menu = KitButton::new("member-sessions")
            .ghost()
            .with_size(Size::XSmall)
            .icon(IconName::RotateCcwClock)
            .label(if self.past.is_none() {
                s::CURRENT_SESSION
            } else {
                s::EARLIER_SESSION
            })
            .dropdown_caret(true)
            .accessibility_label(with(s::SESSIONS_OF, "name", text(agent, "name")))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let theme = Theme::installed(cx).clone();
                let (small, muted) = (theme.typography.text_3xs, theme.colors.muted_foreground);
                let open = |thread: Option<String>| {
                    let view = view.clone();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        let _ = view.update(cx, |this, cx| {
                            this.open_past(thread.clone(), window, cx);
                        });
                    }
                };
                let first = PopupMenuItem::new(s::CURRENT_SESSION).on_click(open(None));
                entries.iter().fold(
                    menu.max_w(px(320.)).item(first),
                    |menu, (thread, task, time)| {
                        let (label, time) = (task.clone(), time.clone());
                        menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div()
                                    .min_w_0()
                                    .py_1()
                                    .child(div().truncate().child(label.clone()))
                                    .child(
                                        div()
                                            .text_size(small)
                                            .text_color(muted)
                                            .child(time.clone()),
                                    )
                            })
                            .accessibility_label(task.clone())
                            .on_click(open(thread.clone())),
                        )
                    },
                )
            });
        Some(menu)
    }

    fn bar(&self, agent: &Value, theme: &Theme, cx: &Context<Self>) -> Div {
        let name = text(agent, "name");
        let muted = theme.colors.muted_foreground;
        div()
            .h(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(theme.colors.border)
            .px_2()
            .child(
                IconButton::new("session-back", IconName::ArrowLeft)
                    .label(s::BACK_TO_CHAT)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconXs)
                    .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
            )
            .child(kit::avatar(
                name,
                text(agent, "color"),
                some_text(agent, "avatar"),
                AvatarSize::Sm,
                false,
                theme,
            ))
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(with(s::SESSION_OF, "name", name)),
            )
            .child(
                div()
                    .truncate()
                    .text_size(theme.typography.text_4xs)
                    .text_color(muted)
                    .child(text(agent, "role").to_owned()),
            )
            .child(div().flex_1())
            .children(self.sessions_menu(agent, cx))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded_full()
                    .bg(theme.colors.muted)
                    .px_2()
                    .py(px(2.))
                    .text_size(theme.typography.text_4xs)
                    .text_color(muted)
                    .child(Icon::new(IconName::Eye).size_3())
                    .child(s::READ_ONLY),
            )
    }

    /// The member's status, and why its model cannot change now.
    fn status_row(&self, agent: &Value, theme: &Theme, cx: &Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let status = shown_status(doc, agent);
        let locked = !workspace.can_edit() || !document::can_change_model(doc, agent);
        let change = (status == Status::Failed)
            .then(|| {
                menus::model(
                    "session-change-model",
                    Some(s::CHANGE_MODEL),
                    Place::Bar,
                    &self.workspace,
                    agent,
                    cx,
                )
            })
            .flatten();
        let retry = (status != Status::Completed && workspace.can_edit())
            .then(|| super::retry_button("session-retry".into(), &self.workspace, agent, cx))
            .flatten();
        let backup = runs::backup(doc, agent).map(|(backup, original)| {
            let detail = with(
                &with(s::BACKUP_DETAIL, "backup", &backup),
                "original",
                &original,
            );
            div()
                .id("session-backup")
                .aria_label(detail)
                .min_w_0()
                .max_w(px(224.))
                .truncate()
                .rounded(theme.sizes.radius_sm)
                .bg(theme.colors.warning.opacity(0.15))
                .px(px(6.))
                .py(px(2.))
                .text_size(theme.typography.text_4xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.warning)
                .child(format!("{} · {backup}", s::BACKUP))
        });
        // As high with its buttons as without, so that the messages above do not move.
        div()
            .h(px(24.))
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(kit::status_pill(status, 0, false, theme))
            .children(retry)
            .children(change)
            .children(backup)
            .when(locked, |this| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme.typography.text_4xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(s::MODEL_LOCKED),
                )
            })
    }

    /// Under the box, like the bar under the message box of a chat.
    fn controls(&self, agent: &Value, cx: &Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let group = some_text(agent, "groupId").and_then(|id| document::group(workspace.doc(), id));
        let effort = menus::effort(&self.workspace, agent, cx);
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .min_w_0()
            .px_1()
            .pt(px(6.))
            .child(menus::member_access(&self.workspace, agent, group, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .children(
                        menus::model(
                            "session-model",
                            None,
                            Place::Bar,
                            &self.workspace,
                            agent,
                            cx,
                        )
                        .map(menus::bounded),
                    )
                    .child(effort),
            )
    }

    fn foot(&self, agent: &Value, theme: &Theme, cx: &Context<Self>) -> Div {
        let note = |icon: IconName, words: String| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(icon).size(px(14.)).flex_none())
                .child(div().flex_1().min_w_0().truncate().child(words))
        };
        let dashed = || {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_dashed()
                .border_color(theme.colors.border)
                .bg(theme.colors.muted.opacity(0.4))
                .px_3()
                .py_2()
                .text_size(theme.typography.text_3xs)
                .text_color(theme.colors.muted_foreground)
        };
        let lane = |content: Div| {
            div()
                .flex_none()
                .w_full()
                .flex()
                .justify_center()
                .px(theme.sizes.workspace_gutter_sm)
                .pb_3()
                // As wide as the messages above and as the chat of a lone agent.
                .child(
                    content
                        .w_full()
                        .min_w_0()
                        .max_w(theme.sizes.chat_content_max_width),
                )
        };
        let name = text(agent, "name");
        let past = past_sessions(agent)
            .into_iter()
            .find(|session| self.past.as_deref() == some_text(session, "threadId"))
            .filter(|_| self.past.is_some());
        if let Some(past) = past {
            let words = with(&with(s::EARLIER_ENDED, "name", name), "time", &ended(past));
            return lane(
                dashed().child(
                    note(IconName::RotateCcwClock, words).child(
                        Button::new("session-current")
                            .label(s::CURRENT_SESSION)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_past(None, window, cx);
                            })),
                    ),
                ),
            );
        }
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let runs: Vec<bool> = some_text(agent, "groupId")
            .and_then(|id| document::group(doc, id))
            .map(|group| runs::working(doc, group))
            .unwrap_or_default()
            .into_iter()
            .filter(|run| text(run.agent, "id") == self.id)
            .map(|run| run.stopping)
            .collect();
        let stop = (!runs.is_empty() && workspace.can_operate()).then(|| {
            let stopping = runs.iter().all(|stopping| *stopping);
            Button::new("session-stop")
                .label(if stopping { s::FORCE_STOP } else { s::STOP })
                .aria_label(with(s::STOP_NAME, "name", name))
                .icon(stop_icon())
                .variant(ButtonVariant::Destructive)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| workspace.stop_member(&this.id, cx));
                }))
        });
        let requests = self
            .watched
            .as_ref()
            .map(|watched| watched.requests.clone());
        lane(
            div()
                .children(requests)
                .child(
                    dashed()
                        .child(
                            note(IconName::Eye, s::ONLY_WATCHED.to_owned())
                                .h(px(24.))
                                .children(stop)
                                .child(
                                    Button::new("session-team-chat")
                                        .label(s::TEAM_CHAT)
                                        .icon(IconName::MessagesSquare)
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Xs)
                                        .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                                ),
                        )
                        .child(self.status_row(agent, theme, cx)),
                )
                .child(self.controls(agent, cx)),
        )
    }
}

impl Render for MemberSession {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let pane = div().size_full().min_h_0().flex().flex_col();
        let Some(agent) = document::agent(self.workspace.read(cx).doc(), &self.id) else {
            return pane;
        };
        if let Some((_, child)) = self.children.last() {
            return pane
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.colors.border)
                        .child(
                            Button::new("member-subagent-back")
                                .label(s::OPEN_PARENT)
                                .icon(IconName::ChevronLeft)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::Ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.children.pop();
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().w_full().child(child.clone()));
        }
        let timeline = self
            .watched
            .as_ref()
            .and_then(|watched| watched.timeline.clone());
        pane.child(self.bar(agent, &theme, cx))
            .child(div().flex_1().min_h_0().w_full().children(timeline))
            .child(self.foot(agent, &theme, cx))
    }
}

fn breadcrumb(workspace: &Entity<Workspace>, agent: &str, title: String, theme: &Theme) -> Div {
    let workspace = workspace.clone();
    let muted = theme.colors.muted_foreground;
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .min_w_0()
        .border_b_1()
        .border_color(theme.colors.border)
        .px_3()
        .py(px(6.))
        .text_xs()
        .child(
            Button::new("session-main-chat")
                .label(s::MAIN_CHAT)
                .icon(IconName::ChevronLeft)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .on_click(move |_, _, cx| {
                    workspace.update(cx, |_, cx| cx.emit(PageEvent::CloseSession));
                }),
        )
        .child(div().truncate().text_color(muted).child(agent.to_owned()))
        .child(div().flex_none().text_color(muted).child("›"))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        )
}

/// A whole chat with a lone agent.
pub struct AgentChat {
    workspace: Entity<Workspace>,
    id: String,
    thread: String,
    /// It is the agent's main chat, with no way back to another.
    is_main: bool,
    timeline: Option<AnyView>,
    around: [Option<AnyView>; 4],
    _workspace: Subscription,
}

impl AgentChat {
    fn new(
        workspace: Entity<Workspace>,
        id: String,
        thread: String,
        is_main: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        workspace.update(cx, Workspace::load_profiles);
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        let context = thread_context(&thread, cx);
        Self {
            workspace,
            id,
            thread,
            is_main,
            timeline: timeline::part(&context, window, cx),
            around: [
                banners::part(&context, window, cx),
                requests::part(&context, window, cx),
                queue::part(&context, window, cx),
                composer::part(&context, window, cx),
            ],
            _workspace: follow,
        }
    }

    /// Whether the agent's instructions changed after the last message of the user, so that the
    /// next message is the first to carry them.
    fn has_newer_profile(&self, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        let Some(thread) = workspace.thread(&self.thread) else {
            return false;
        };
        let profile = some_text(thread, "agentProfileId").and_then(|id| workspace.profile(id));
        let since = some_text(thread, "latestUserMessageAt").unwrap_or(text(thread, "createdAt"));
        profile.is_some_and(|profile| {
            match (date_parse(text(&profile, "updatedAt")), date_parse(since)) {
                (Some(changed), Some(since)) => changed > since,
                _ => false,
            }
        })
    }
}

impl Render for AgentChat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let workspace = self.workspace.read(cx);
        let name = document::agent(workspace.doc(), &self.id)
            .map(|agent| text(agent, "name"))
            .unwrap_or_default();
        let title = workspace
            .thread(&self.thread)
            .map(|thread| text(thread, "title").trim())
            .filter(|title| !title.is_empty())
            .unwrap_or(s::NEW_SESSION);
        let updated = self.has_newer_profile(cx).then(|| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .border_b_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.info.opacity(0.08))
                .px_3()
                .py(px(6.))
                .text_size(theme.typography.text_3xs)
                .text_color(theme.colors.info_foreground)
                .child(Icon::new(IconName::Info).size(px(14.)).flex_none())
                .child(with(s::PROFILE_UPDATED, "name", name))
        });
        let [banners, requests, queue, composer] = self.around.clone();
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .when(!self.is_main, |this| {
                this.child(breadcrumb(&self.workspace, name, title.to_owned(), &theme))
            })
            .children(updated)
            .children(banners)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .children(self.timeline.clone()),
            )
            .children(requests)
            .children(queue)
            .children(composer)
    }
}

pub struct NewSession {
    workspace: Entity<Workspace>,
    id: String,
    project: Option<String>,
    message: Block,
    busy: bool,
    _subscriptions: [Subscription; 2],
}

impl NewSession {
    fn new(
        workspace: Entity<Workspace>,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        workspace.update(cx, Workspace::load_profiles);
        let name = document::agent(workspace.read(cx).doc(), &id)
            .map(|agent| text(agent, "name").to_owned())
            .unwrap_or_default();
        let message = Block::new("", "", window, cx, |_: &mut Self, _, _, cx| cx.notify());
        message.state.update(cx, |state, cx| {
            state.set_placeholder(format!("{}…", with(s::MESSAGE, "name", &name)), window, cx);
            state.set_submit_on_enter(true, cx);
            state.focus(window, cx);
        });
        let subscriptions = [
            cx.observe(&workspace, |_, _, cx| cx.notify()),
            cx.subscribe_in(&message.state, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                    this.send(cx);
                }
            }),
        ];
        Self {
            workspace,
            id,
            project: None,
            message,
            busy: false,
            _subscriptions: subscriptions,
        }
    }

    /// The project the session runs in: the picked one, else the open one.
    fn project(&self, cx: &App) -> Option<String> {
        let workspace = self.workspace.read(cx);
        self.project
            .clone()
            .or_else(|| workspace.project().map(|project| project.id.clone()))
    }

    pub fn send(&mut self, cx: &mut Context<Self>) {
        let message = self.message.state.read(cx).value().trim().to_owned();
        let Some(project) = self
            .project(cx)
            .filter(|_| !message.is_empty() && !self.busy)
        else {
            return;
        };
        self.busy = true;
        cx.notify();
        let (view, id) = (cx.weak_entity(), self.id.clone());
        self.workspace.update(cx, |workspace, cx| {
            let page = cx.weak_entity();
            let started = move |answer: Result<String, String>, cx: &mut App| {
                let _ = view.update(cx, |this, cx| {
                    this.busy = false;
                    cx.notify();
                });
                let event = match answer {
                    Ok(thread) => PageEvent::OpenThread(thread),
                    Err(error) => PageEvent::Failed(s::NOT_STARTED.to_owned(), error),
                };
                // The caller still holds the workspace while it hands over the answer.
                cx.defer(move |cx| {
                    let _ = page.update(cx, |_, cx| cx.emit(event));
                });
            };
            workspace.start_session(&id, project, message, started, cx);
        });
    }
}

impl Render for NewSession {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let workspace = self.workspace.read(cx);
        let pane = div().size_full().min_h_0().flex().flex_col();
        let Some(agent) = document::agent(workspace.doc(), &self.id) else {
            return pane;
        };
        let name = text(agent, "name").to_owned();
        let picked = self.project(cx).unwrap_or_default();
        let title = workspace
            .projects()
            .iter()
            .find(|project| project.id == picked)
            .map(|project| project.title.clone())
            .unwrap_or_default();
        let muted = theme.colors.muted_foreground;
        let small = theme.typography.text_3xs;
        let project = if workspace.projects().len() > 1 {
            let options = workspace
                .projects()
                .iter()
                .map(|project| {
                    Entry::new(project.id.clone(), project.title.clone())
                        .detail(project.root.clone())
                })
                .collect();
            let view = cx.weak_entity();
            Pick {
                id: "session-project".into(),
                label: title.into(),
                name: s::CHANGE_PROJECT.into(),
                icon: Some(IconName::Folder),
                heading: None,
                note: None,
                options,
                value: picked.into(),
                place: Place::Bar,
                disabled: self.busy,
            }
            .show(move |id, _, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.project = Some(id.to_owned());
                    cx.notify();
                });
            })
        } else {
            div()
                .truncate()
                .px_1()
                .text_size(small)
                .text_color(muted)
                .child(title)
                .into_any_element()
        };
        let model = model_label(
            workspace.providers(),
            text(agent, "providerInstanceId"),
            text(agent, "model"),
        );
        let empty = self.message.state.read(cx).value().trim().is_empty();
        let field = crate::ui::TextareaField::new("session-message", self.message.state.clone())
            .aria_label(with(s::MESSAGE, "name", &name))
            .height(px(72.))
            .disabled(self.busy);
        pane.child(breadcrumb(
            &self.workspace,
            &name,
            s::NEW_SESSION.to_owned(),
            &theme,
        ))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .p_6()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(with(s::WHAT_TO_DO, "name", &name)),
                )
                .child(
                    div()
                        .w_full()
                        .max_w(px(672.))
                        .rounded(theme.sizes.radius_xl)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.background)
                        .p_2()
                        .shadow_xs()
                        .child(field)
                        .child(
                            div()
                                .mt(px(6.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(project)
                                .child(
                                    div()
                                        .truncate()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(theme.colors.border.opacity(0.7))
                                        .px_2()
                                        .py(px(2.))
                                        .text_size(small)
                                        .text_color(muted)
                                        .child(model),
                                )
                                .child(div().flex_1())
                                .child(
                                    IconButton::new("session-send", IconName::ArrowUp)
                                        .label(s::SEND)
                                        .variant(ButtonVariant::Default)
                                        .size(ButtonSize::IconSm)
                                        .disabled(self.busy || empty || !workspace.can_operate())
                                        .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                                ),
                        ),
                ),
        )
    }
}
