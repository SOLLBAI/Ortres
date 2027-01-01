//! My Agents: the list on the left (`AgentsConversationList.tsx`, `TeamSessionsBox.tsx`,
//! `AgentSessionList.tsx`).

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::kit::{self, AvatarSize};
use super::rows::{self, Row, Session, SessionState};
use super::strings as s;
use super::workspace::document::{self as document, MemberBadge, some_text, text};
use super::workspace::{
    Activity, Conversation, Workspace, edits, iso_now, now_ms, thread_activity,
};
use super::{AgentSession, AgentsPage};
use crate::theme::Theme;
use crate::ui::brand::BrandIcon;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, InputField, InputSize, SegmentedTab,
    SegmentedTabs,
};

const SHOWN_SESSIONS: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Unread,
    NeedsYou,
}

impl Filter {
    fn id(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Unread => "unread",
            Self::NeedsYou => "needs-you",
        }
    }

    fn parse(id: &str) -> Self {
        match id {
            "unread" => Self::Unread,
            "needs-you" => Self::NeedsYou,
            _ => Self::All,
        }
    }
}

/// What a row or a session menu asks of the page.
type Act = Rc<dyn Fn(&mut AgentsPage, &mut Window, &mut Context<AgentsPage>)>;

struct MenuEntry {
    icon: IconName,
    label: &'static str,
    disabled: bool,
    danger: bool,
    act: Act,
}

fn entry(
    icon: IconName,
    label: &'static str,
    act: impl Fn(&mut AgentsPage, &mut Window, &mut Context<AgentsPage>) + 'static,
) -> MenuEntry {
    MenuEntry {
        icon,
        label,
        disabled: false,
        danger: false,
        act: Rc::new(act),
    }
}

fn fill_menu(
    mut menu: PopupMenu,
    entries: &[MenuEntry],
    page: &WeakEntity<AgentsPage>,
) -> PopupMenu {
    for (index, entry) in entries.iter().enumerate() {
        if entry.danger && index > 0 {
            menu = menu.separator();
        }
        let (page, act) = (page.clone(), Rc::clone(&entry.act));
        let item = PopupMenuItem::new(entry.label)
            .icon(entry.icon)
            .disabled(entry.disabled)
            .on_click(move |_, window, cx| {
                let _ = page.update(cx, |page, cx| act(page, window, cx));
            });
        menu = menu.item(if entry.danger { item.danger() } else { item });
    }
    menu
}

impl AgentsPage {
    fn is_unread(&self, row: &Row, selected: Option<&str>) -> bool {
        let Some((at, role)) = &row.last_message else {
            return false;
        };
        selected != Some(row.key.as_str())
            && role != "user"
            && self.read_at.get(&row.key).is_none_or(|seen| at > seen)
    }

    /// Whether a question or a plan of the row waits, and whether the row needs the user.
    pub(super) fn needs_you(workspace: &Workspace, row: &Row) -> (bool, bool) {
        let asks = |thread: &Value| thread_activity(thread) == Activity::NeedsYou;
        let doc = match &row.project_id {
            Some(project) => workspace.other(project),
            None => Some(workspace.doc()),
        };
        let proposes = doc.is_some_and(|doc| {
            let ids = row.sessions.iter().map(|session| session.agent_id.as_str());
            document::waits_for_approval(doc, ids)
        });
        let asking = row
            .sessions
            .iter()
            .filter_map(|session| workspace.thread(session.thread_id.as_deref()?))
            .any(asks)
            || rows::agent_sessions(workspace, row).into_iter().any(asks);
        let asked = row.is_team
            && doc.is_some_and(|doc| {
                let mut messages = document::messages(doc, &row.id).iter();
                messages.any(document::is_asking)
            });
        let waiting = proposes || asking || asked;
        let has = |status| row.sessions.iter().any(|session| session.status == status);
        // While others in the team still work, its manager deals with a member that failed.
        let failed =
            has(document::Status::Failed) && !(row.is_team && has(document::Status::Running));
        (waiting, waiting || failed)
    }

    fn sessions_shown(&self, row: &Row) -> bool {
        !self.folded.contains(&format!("{}:{}", row.is_team, row.id))
    }

    fn toggle_sessions(&mut self, row: &Row, cx: &mut Context<Self>) {
        let key = format!("{}:{}", row.is_team, row.id);
        if !self.folded.remove(&key) {
            self.folded.insert(key);
        }
        cx.notify();
    }

    fn open_row(&mut self, row: &Row, cx: &mut Context<Self>) {
        self.read_at.insert(row.key.clone(), iso_now());
        if let Some(project) = &row.project_id {
            self.workspace
                .update(cx, |workspace, cx| workspace.select_project(project, cx));
        }
        let conversation = if row.is_team {
            Conversation::Team(row.id.clone())
        } else {
            Conversation::Agent(row.id.clone())
        };
        self.open(Some(conversation), cx);
    }

    fn row_menu(&self, row: &Row, has_sessions: bool, can_edit: bool) -> Vec<MenuEntry> {
        let here = row.project_id.is_none();
        let is_team = row.is_team;
        let id = row.id.clone();
        let mut entries = vec![{
            let row = row.clone();
            entry(
                IconName::MessageSquare,
                if is_team {
                    s::OPEN_TEAM_CHAT
                } else {
                    s::OPEN_CHAT
                },
                move |page, _, cx| page.open_row(&row, cx),
            )
        }];
        if is_team && here {
            let id = id.clone();
            entries.push(entry(
                IconName::Settings,
                s::TEAM_OVERVIEW,
                move |page, window, cx| {
                    page.open_overview(&id, window, cx);
                },
            ));
        }
        if here && can_edit {
            if is_team && row.editable {
                let id = id.clone();
                entries.push(entry(
                    IconName::Pencil,
                    s::EDIT_TEAM,
                    move |page, window, cx| {
                        page.open_overview(&id, window, cx);
                    },
                ));
            } else if !is_team {
                let id = id.clone();
                entries.push(entry(
                    IconName::Pencil,
                    s::EDIT_AGENT,
                    move |page, window, cx| page.open_details(&id, window, cx),
                ));
            }
            let (icon, label) = if row.favorite {
                (IconName::PinOff, s::UNPIN)
            } else {
                (IconName::Pin, s::PIN)
            };
            let id = id.clone();
            entries.push(entry(icon, label, move |page, _, cx| {
                page.toggle_pin(is_team, &id, cx);
            }));
        }
        if has_sessions {
            let label = if self.sessions_shown(row) {
                s::HIDE_SESSIONS
            } else {
                s::SHOW_SESSIONS
            };
            let row = row.clone();
            entries.push(entry(IconName::ChevronRight, label, move |page, _, cx| {
                page.toggle_sessions(&row, cx);
            }));
        }
        if here && can_edit {
            let label = if is_team {
                s::DELETE_TEAM
            } else {
                s::DELETE_AGENT
            };
            entries.push(MenuEntry {
                danger: true,
                ..entry(IconName::Trash, label, move |page, window, cx| {
                    page.ask_delete(is_team, &id, window, cx);
                })
            });
        }
        entries
    }

    pub(super) fn toggle_pin(&mut self, is_team: bool, id: &str, cx: &mut Context<Self>) {
        let id = id.to_owned();
        let kind = if is_team { "groups" } else { "agents" };
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(move |doc| edits::toggle(doc, kind, &id, "favorite"), cx);
        });
    }

    pub(super) fn render_list(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let workspace = self.workspace.clone();
        let workspace = workspace.read(cx);
        let can_edit = workspace.can_edit();
        let (all, _) = rows::all_rows(workspace);
        let selected = workspace.selection().map(|selection| match selection {
            Conversation::Team(id) => format!("team:{id}"),
            Conversation::Agent(id) => format!("agent:{id}"),
        });
        let needs: Vec<(bool, bool)> = all
            .iter()
            .map(|row| Self::needs_you(workspace, row))
            .collect();
        let needs_count = needs.iter().filter(|(_, needs)| *needs).count();
        let needle = self.search.read(cx).value().trim().to_lowercase();
        let empty = all.is_empty();
        let shown: Vec<(Row, (bool, bool), Vec<Value>)> = all
            .into_iter()
            .zip(needs)
            .filter(|(row, needs)| match self.filter {
                Filter::All => true,
                Filter::Unread => self.is_unread(row, selected.as_deref()),
                Filter::NeedsYou => needs.1,
            })
            .filter(|(row, _)| {
                needle.is_empty()
                    || row.name.to_lowercase().contains(&needle)
                    || row.subtitle.to_lowercase().contains(&needle)
            })
            .map(|(row, needs)| {
                let sessions = rows::agent_sessions(workspace, &row)
                    .into_iter()
                    .cloned()
                    .collect();
                (row, needs, sessions)
            })
            .collect();
        let threads: std::collections::HashMap<String, Value> = shown
            .iter()
            .flat_map(|(row, ..)| &row.sessions)
            .filter_map(|session| session.thread_id.as_deref())
            .filter_map(|id| Some((id.to_owned(), workspace.thread(id)?.clone())))
            .collect();
        let project_titles: std::collections::HashMap<String, String> = workspace
            .projects()
            .iter()
            .map(|project| (project.id.clone(), project.title.clone()))
            .collect();
        let deleted: Vec<(Row, i64)> = rows::deleted_rows(workspace.doc())
            .into_iter()
            .map(|(row, group)| (row, document::deletion_remaining_ms(group, now_ms())))
            .collect();

        self.row_order = shown.iter().map(|(row, ..)| row.key.clone()).collect();
        let pinned = shown.iter().filter(|(row, ..)| row.favorite).count();
        let mut ticks = self.deleted_open && !deleted.is_empty();
        let mut body = div().flex().flex_col().px_3().py(px(6.));
        if empty {
            body = body.child(empty_list(can_edit, theme));
        } else if shown.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .py_8()
                    .text_color(theme.colors.muted_foreground)
                    .child(Icon::new(IconName::Users).size_6())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.colors.foreground)
                            .child(s::NO_MATCH),
                    ),
            );
        }
        for (index, (row, needs, sessions)) in shown.iter().enumerate() {
            if index == 0 && pinned > 0 {
                body = body.child(
                    div()
                        .px_2()
                        .pt_2()
                        .pb_1()
                        .text_size(theme.typography.text_4xs)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.colors.muted_foreground)
                        .child(s::PINNED),
                );
            }
            if index == pinned && pinned > 0 {
                body = body.child(div().mx_1().my(px(6.)).h(px(1.)).bg(theme.colors.border));
            }
            let is_selected = selected.as_deref() == Some(row.key.as_str());
            body = body.child(self.row(row, *needs, sessions, is_selected, can_edit, theme, cx));
            if !self.sessions_shown(row) {
                continue;
            }
            if row.is_team && !row.sessions.is_empty() {
                let mut members = div()
                    .mb_1()
                    .ml(px(28.))
                    .border_l_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .pl_1()
                    .flex()
                    .flex_col();
                for session in &row.sessions {
                    let thread = session.thread_id.as_ref().and_then(|id| threads.get(id));
                    ticks |= session.state(thread) == SessionState::Running
                        && session.started_at.is_some();
                    members = members.child(member(row, session, thread, can_edit, theme, cx));
                }
                body = body.child(members);
            } else if !sessions.is_empty() {
                body = body.child(self.agent_sessions(row, sessions, &project_titles, theme, cx));
            }
        }
        self.tick(ticks.then_some(Duration::from_secs(1)), cx);

        div()
            .w(px(300.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme.colors.border)
            .child(self.list_header(needs_count, can_edit, theme, cx))
            .child(
                div()
                    .id("agents-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.list_scroll)
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let step = match event.keystroke.key.as_str() {
                            "down" => 1,
                            "up" => -1,
                            _ => return,
                        };
                        cx.stop_propagation();
                        this.focus_row(step, window, cx);
                    }))
                    .child(body),
            )
            .children((!deleted.is_empty()).then(|| self.deleted(&deleted, can_edit, theme, cx)))
            .into_any_element()
    }

    fn focus_row(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.row_order.len().saturating_sub(1);
        let at = self.row_order.iter().position(|key| {
            self.row_focus
                .get(key)
                .is_some_and(|handle| handle.contains_focused(window, cx))
        });
        let next = match at {
            None => 0,
            Some(0) if step < 0 => last,
            Some(at) => at.saturating_add_signed(step).min(last),
        };
        if let Some(handle) = self
            .row_order
            .get(next)
            .and_then(|key| self.row_focus.get(key))
        {
            window.focus(handle, cx);
        }
    }

    fn list_header(
        &self,
        needs_count: usize,
        can_edit: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let needs = if needs_count > 0 {
            s::with(s::NEEDS_YOU_COUNT, "count", &needs_count.to_string())
        } else {
            s::NEEDS_YOU.to_owned()
        };
        let page = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p_3()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .child(
                        div()
                            .text_sm()
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(s::MY_AGENTS),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme.typography.text_3xs)
                            .line_height(px(14.))
                            .text_color(theme.colors.muted_foreground)
                            .child(s::MY_AGENTS_DETAIL),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div().flex_1().min_w_0().child(
                            InputField::new("agents-search", self.search.clone())
                                .size(InputSize::Sm)
                                .icon(IconName::Search)
                                .aria_label(s::SEARCH_AGENTS),
                        ),
                    )
                    .child(
                        IconButton::new("agents-new", IconName::Plus)
                            .label(s::NEW_AGENT)
                            .tooltip(s::NEW_AGENT)
                            .variant(ButtonVariant::Default)
                            .size(ButtonSize::IconSm)
                            .disabled(!can_edit)
                            .on_click(|_, _, cx| {
                                crate::shell::navigate("/agents/new?type=agent", cx)
                            }),
                    )
                    .child(
                        IconButton::new("agents-new-team", IconName::Users)
                            .label(s::NEW_TEAM)
                            .tooltip(s::NEW_TEAM)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::IconSm)
                            .disabled(!can_edit)
                            .on_click(|_, _, cx| {
                                crate::shell::navigate("/agents/new?type=team", cx)
                            }),
                    ),
            )
            .child(
                SegmentedTabs::new(
                    "agents-filter",
                    vec![
                        SegmentedTab::new(Filter::All.id(), s::ALL),
                        SegmentedTab::new(Filter::Unread.id(), s::UNREAD),
                        SegmentedTab::new(Filter::NeedsYou.id(), needs),
                    ],
                    self.filter.id(),
                )
                .compact()
                .on_change(move |id, _, cx| {
                    let filter = Filter::parse(id);
                    let _ = page.update(cx, |page, cx| {
                        page.filter = filter;
                        cx.notify();
                    });
                }),
            )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one row of the list, drawn in one place"
    )]
    fn row(
        &mut self,
        row: &Row,
        (waiting, needs): (bool, bool),
        sessions: &[Value],
        selected: bool,
        can_edit: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_sessions = if row.is_team {
            !row.sessions.is_empty()
        } else {
            !sessions.is_empty()
        };
        let can_start = can_edit && !row.is_team && row.project_id.is_none();
        let focus = self
            .row_focus
            .entry(row.key.clone())
            .or_insert_with(|| cx.focus_handle())
            .clone();
        let colors = theme.colors;
        let opened = row.clone();
        let menu: Rc<[MenuEntry]> = self.row_menu(row, has_sessions, can_edit).into();
        let page = cx.weak_entity();
        let reserve = match (can_start, has_sessions) {
            (true, _) => px(64.),
            (false, true) => px(36.),
            (false, false) => px(8.),
        };
        let mut words = div().flex().items_center().gap(px(6.)).min_w_0();
        if needs {
            words = words.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded_full()
                    .bg(colors.warning.opacity(0.15))
                    .px(px(6.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.warning_foreground)
                    .child(kit::dot(colors.warning))
                    .child(if waiting {
                        s::WAITING_FOR_YOU
                    } else {
                        s::STUCK
                    }),
            );
        }
        let button = kit::pressable(SharedString::from(row.key.clone()), theme)
            .track_focus(&focus)
            .aria_label(row.name.clone())
            .mb(px(2.))
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(theme.sizes.radius_lg)
            .pl_2()
            .py_2()
            .pr(reserve)
            .when(selected, |this| this.bg(colors.accent))
            .when(!selected, |this| {
                this.hover(move |style| style.bg(colors.accent.opacity(0.6)))
            })
            .on_click(cx.listener(move |this, _, _, cx| this.open_row(&opened, cx)))
            .child(kit::avatar(
                &row.name,
                &row.color,
                row.avatar.as_deref(),
                AvatarSize::Md,
                row.is_team,
                theme,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // The words sat 2 px above the web's on screen.
                    .relative()
                    .top(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .line_height(px(16.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(row.name.clone()),
                            )
                            .when(row.favorite, |this| {
                                this.child(
                                    Icon::new(IconName::Pin)
                                        .size(px(10.))
                                        .text_color(colors.primary),
                                )
                            }),
                    )
                    .child(
                        words
                            .line_height(px(14.))
                            .text_size(theme.typography.text_3xs)
                            .text_color(colors.muted_foreground)
                            .child(div().truncate().child(row.subtitle.clone())),
                    ),
            )
            .when(!needs, |this| this.child(kit::dot(row.status.color(theme))))
            .context_menu(move |popup, _, _| fill_menu(popup, &menu, &page));
        let mut buttons = div()
            .absolute()
            .right(px(6.))
            .top(px(14.))
            .flex()
            .items_center();
        if can_start {
            let id = row.id.clone();
            buttons = buttons.child(
                IconButton::new(format!("new-session-{}", row.id), IconName::Plus)
                    .label(format!("New session with {}", row.name))
                    .tooltip(s::NEW_SESSION)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconXs)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_agent_session(&id, AgentSession::New, window, cx);
                    })),
            );
        }
        if has_sessions {
            let shown = self.sessions_shown(row);
            let label = if shown {
                s::HIDE_SESSIONS_OF
            } else {
                s::SHOW_SESSIONS_OF
            };
            let toggled = row.clone();
            buttons = buttons.child(
                KitButton::new(SharedString::from(format!("sessions-{}", row.key)))
                    .ghost()
                    .with_size(Size::XSmall)
                    .size(px(24.))
                    .icon(if shown {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .aria_expanded(shown)
                    .accessibility_label(s::with(label, "name", &row.name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_sessions(&toggled, cx);
                    })),
            );
        }
        div()
            .relative()
            .child(button)
            .child(buttons)
            .into_any_element()
    }

    fn agent_sessions(
        &self,
        row: &Row,
        sessions: &[Value],
        projects: &std::collections::HashMap<String, String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = self.expanded.contains(&row.id);
        let open = match &self.agent_session {
            Some(AgentSession::Thread(id)) => Some(id.as_str()),
            _ => None,
        };
        let now = now_ms();
        let colors = theme.colors;
        let mut items = div()
            .mb_1()
            .ml_6()
            .border_l_1()
            .border_color(colors.border)
            .pl(px(6.))
            .flex()
            .flex_col();
        let shown = if expanded {
            sessions.len()
        } else {
            SHOWN_SESSIONS
        };
        for thread in sessions.iter().take(shown) {
            let id = text(thread, "id").to_owned();
            let selected = open == Some(id.as_str());
            let title = match text(thread, "title").trim() {
                "" => s::NEW_SESSION,
                title => title,
            };
            let used = some_text(thread, "latestUserMessageAt")
                .unwrap_or_else(|| text(thread, "updatedAt"));
            let agent = row.id.clone();
            items = items.child(
                kit::pressable(SharedString::from(format!("session-{id}")), theme)
                    .aria_label(title.to_owned())
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(theme.sizes.radius_md)
                    .px(px(6.))
                    .py_1()
                    .text_size(theme.typography.text_3xs)
                    .when(selected, |this| this.bg(colors.accent))
                    .when(!selected, |this| {
                        this.hover(move |style| style.bg(colors.accent.opacity(0.6)))
                    })
                    .child(kit::dot(thread_activity(thread).color(theme)))
                    .child(div().flex_1().min_w_0().truncate().child(title.to_owned()))
                    .children(projects.get(text(thread, "projectId")).map(|project| {
                        div()
                            .flex_none()
                            .max_w(relative(0.4))
                            .truncate()
                            .text_color(colors.muted_foreground)
                            .child(project.clone())
                    }))
                    .children(
                        ortres_shared::date_parse::date_parse(used)
                            .map(|at| crate::screens::settings::archived::ago(now - at))
                            .map(|time| {
                                div()
                                    .flex_none()
                                    .text_color(colors.muted_foreground)
                                    .child(time)
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_agent_session(
                            &agent,
                            AgentSession::Thread(id.clone()),
                            window,
                            cx,
                        );
                    })),
            );
        }
        if sessions.len() > SHOWN_SESSIONS {
            let label = if expanded {
                s::SHOW_LESS.to_owned()
            } else {
                s::with(
                    s::SHOW_MORE,
                    "count",
                    &(sessions.len() - SHOWN_SESSIONS).to_string(),
                )
            };
            let id = row.id.clone();
            items = items.child(
                kit::pressable(SharedString::from(format!("more-{}", row.id)), theme)
                    .rounded(theme.sizes.radius_md)
                    .px(px(6.))
                    .py_1()
                    .text_size(theme.typography.text_3xs)
                    .text_color(colors.muted_foreground)
                    .hover(move |style| style.bg(colors.accent.opacity(0.6)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&id) {
                            this.expanded.insert(id.clone());
                        }
                        cx.notify();
                    })),
            );
        }
        items
    }

    fn deleted(
        &self,
        rows: &[(Row, i64)],
        can_edit: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = theme.colors;
        let mut place = div()
            .flex_none()
            .border_t_1()
            .border_color(colors.border)
            .p(px(6.))
            .child(
                kit::pressable("agents-deleted", theme)
                    .aria_expanded(self.deleted_open)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(theme.sizes.radius_md)
                    .px_2()
                    .py(px(6.))
                    .text_size(theme.typography.text_4xs)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.muted_foreground)
                    .hover(move |style| style.bg(colors.accent.opacity(0.6)))
                    .child(Icon::new(IconName::Trash).size_3())
                    .child(s::RECENTLY_DELETED)
                    .child(rows.len().to_string())
                    .child(div().flex_1())
                    .child(
                        Icon::new(if self.deleted_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronUp
                        })
                        .size(px(14.)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.deleted_open = !this.deleted_open;
                        cx.notify();
                    })),
            );
        if !self.deleted_open {
            return place;
        }
        let mut items = div()
            .id("agents-deleted-rows")
            .mt_1()
            .max_h(px(224.))
            .overflow_y_scroll();
        for (row, remaining) in rows {
            let (id, is_team, ends) = (row.id.clone(), row.is_team, row.id.clone());
            let when = if *remaining == 0 {
                s::AWAITING_DELETION.to_owned()
            } else {
                s::with(
                    s::DELETES_IN,
                    "time",
                    &document::deletion_countdown(*remaining),
                )
            };
            items = items.child(
                div()
                    .mb(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p_2()
                    .child(div().opacity(0.6).child(kit::avatar(
                        &row.name,
                        &row.color,
                        row.avatar.as_deref(),
                        AvatarSize::Md,
                        true,
                        theme,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .opacity(0.6)
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(row.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme.typography.text_3xs)
                                    .text_color(colors.muted_foreground)
                                    .child(when),
                            ),
                    )
                    .when(*remaining > 0 && can_edit, |this| {
                        this.child(
                            Button::new(format!("undo-{id}"))
                                .label(s::UNDO)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let id = id.clone();
                                    this.workspace.update(cx, |workspace, cx| {
                                        if is_team {
                                            workspace.restore_team(&id, cx);
                                        } else {
                                            workspace.restore_agent(&id, cx);
                                        }
                                    });
                                })),
                        )
                        .when(!is_team, |this| {
                            this.child(
                                IconButton::new(
                                    SharedString::from(format!("delete-now-{ends}")),
                                    IconName::Trash,
                                )
                                .label(s::DELETE_NOW)
                                .tooltip(s::DELETE_NOW)
                                .variant(ButtonVariant::GhostMuted)
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.ask_delete_now(&ends, window, cx);
                                    },
                                )),
                            )
                        })
                    }),
            );
        }
        place = place.child(items);
        place
    }
}

fn empty_list(can_edit: bool, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_3()
        .px_3()
        .py_8()
        .text_center()
        .child(
            Icon::new(IconName::Users)
                .size_6()
                .text_color(theme.colors.muted_foreground),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(s::START_WITH_TEAM),
                )
                .child(
                    div()
                        .text_size(theme.typography.text_3xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(s::START_WITH_TEAM_DETAIL),
                ),
        )
        .when(can_edit, |this| {
            this.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        Button::new("agents-empty-team")
                            .label(s::CREATE_TEAM)
                            .size(ButtonSize::Sm)
                            .on_click(|_, _, cx| {
                                crate::shell::navigate("/agents/new?type=team", cx)
                            }),
                    )
                    .child(
                        Button::new("agents-empty-agent")
                            .label(s::CREATE_ONE_AGENT)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(|_, _, cx| {
                                crate::shell::navigate("/agents/new?type=agent", cx)
                            }),
                    ),
            )
        })
}

pub fn badge(badge: MemberBadge, theme: &Theme) -> Div {
    let (icon, label) = match badge {
        MemberBadge::Leader => (IconName::Crown, s::TEAM_LEADER),
        MemberBadge::Manager => (IconName::Shield, s::MANAGER),
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .rounded(px(4.))
        .bg(theme.colors.primary.opacity(0.1))
        .h(px(10.))
        .px_1()
        .line_height(px(8.))
        .text_size(theme.typography.text_4xs)
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.colors.primary)
        .child(Icon::new(icon).size(px(10.)))
        .child(label)
}

/// The line under a member's name: what it does, else its model behind the provider's mark.
fn model_line(
    session: &Session,
    state: SessionState,
    team: &str,
    thread: Option<&Value>,
    theme: &Theme,
) -> Div {
    let detail = session.detail(state, team, thread);
    let brand = detail
        .ends_with(&format!("· {}", session.short_model()))
        .then(|| BrandIcon::of(&session.driver))
        .flatten();
    let color = if state == SessionState::Failed {
        theme.colors.destructive_foreground
    } else {
        theme.colors.muted_foreground
    };
    div()
        .mt(px(2.))
        .flex()
        .items_center()
        .gap_1()
        .min_w_0()
        .text_size(theme.typography.text_4xs)
        .line_height(px(8.))
        .text_color(color)
        .children(brand.map(|brand| brand.size(px(12.)).color(color)))
        .child(div().truncate().child(detail))
}

/// One member's session under its team (`SessionRow`).
fn member(
    row: &Row,
    session: &Session,
    thread: Option<&Value>,
    can_edit: bool,
    theme: &Theme,
    cx: &mut Context<AgentsPage>,
) -> AnyElement {
    let colors = theme.colors;
    let state = session.state(thread);
    let color = match state {
        SessionState::Running => colors.info,
        SessionState::NeedsYou => colors.warning,
        SessionState::Failed => colors.error,
        SessionState::Paused => colors.muted_foreground.opacity(0.5),
        SessionState::Idle => colors.muted_foreground.opacity(0.4),
        SessionState::None => colors.transparent,
    };
    let here = row.project_id.is_none();
    let has_session = session.thread_id.is_some();
    let open: Act = {
        let (row, agent) = (row.clone(), session.agent_id.clone());
        Rc::new(move |page, window, cx| {
            if row.project_id.is_some() {
                page.open_row(&row, cx);
            } else if has_session {
                page.open_member_session(&agent, window, cx);
            }
        })
    };
    let mut entries = vec![MenuEntry {
        icon: IconName::MessageSquare,
        label: if has_session {
            s::VIEW_SESSION
        } else {
            s::NO_SESSION_YET
        },
        disabled: !has_session,
        danger: false,
        act: Rc::clone(&open),
    }];
    if can_edit && here {
        let id = session.agent_id.clone();
        entries.push(entry(
            IconName::Pencil,
            s::EDIT_AGENT,
            move |page, window, cx| page.open_details(&id, window, cx),
        ));
        let id = session.agent_id.clone();
        entries.push(MenuEntry {
            danger: true,
            ..entry(
                IconName::Trash,
                s::REMOVE_FROM_TEAM,
                move |page, window, cx| {
                    page.ask_delete(false, &id, window, cx);
                },
            )
        });
    }
    let entries: Rc<[MenuEntry]> = entries.into();
    let (page, more_page, more) = (cx.weak_entity(), cx.weak_entity(), Rc::clone(&entries));
    let group = SharedString::from(format!("member-{}", session.agent_id));
    let label = if has_session {
        s::VIEW_SESSION_OF
    } else {
        s::HAS_NO_SESSION
    };
    let about: Vec<&str> = [session.role.as_str(), session.runtime.as_str()]
        .into_iter()
        .chain(session.task.as_deref())
        .filter(|line| !line.is_empty())
        .collect();
    let pausable = !has_session
        && here
        && can_edit
        && matches!(state, SessionState::Running | SessionState::Paused);
    div()
        .group(group.clone())
        .flex()
        .items_center()
        .gap_1()
        .px_1()
        .child(
            kit::pressable(group.clone(), theme)
                .aria_label(s::with(label, "name", &session.name))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded(theme.sizes.radius_md)
                // With the border of `pressable` this is the web's 4 px, a 36 px row.
                .p(px(3.))
                .hover(move |style| style.bg(colors.accent.opacity(0.6)))
                .tooltip(kit::hint(about.join("\n")))
                .on_click(cx.listener(move |page, _, window, cx| open(page, window, cx)))
                .child(kit::dot(color).when(state == SessionState::None, |this| {
                    this.border_1()
                        .border_color(colors.muted_foreground.opacity(0.5))
                }))
                .child(kit::avatar(
                    &session.name,
                    &session.color,
                    session.avatar.as_deref(),
                    AvatarSize::Sm,
                    false,
                    theme,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(theme.typography.text_3xs)
                                        .line_height(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(state == SessionState::Running, |this| {
                                            this.text_color(colors.info_foreground)
                                        })
                                        .child(session.name.clone()),
                                )
                                .children(session.badge.map(|it| badge(it, theme))),
                        )
                        .child(model_line(session, state, &row.name, thread, theme)),
                )
                .children(
                    session
                        .started_at
                        .as_deref()
                        .filter(|_| state == SessionState::Running)
                        .map(|at| {
                            div()
                                .flex_none()
                                .text_size(theme.typography.text_4xs)
                                .text_color(colors.muted_foreground)
                                .child(rows::elapsed(at, now_ms()))
                        }),
                )
                .context_menu(move |popup, _, _| fill_menu(popup, &entries, &page)),
        )
        .when(pausable, |this| {
            let paused = state == SessionState::Paused;
            let id = session.agent_id.clone();
            let (icon, label, next) = if paused {
                (IconName::Play, s::RESUME, "running")
            } else {
                (IconName::Pause, s::PAUSE, "paused")
            };
            this.child(
                IconButton::new(format!("pause-{id}"), icon)
                    .label(format!("{label} {}", session.name))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconXs)
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.workspace.update(cx, |workspace, cx| {
                            workspace.update_agent(&id, json!({ "status": next }), cx);
                        });
                    })),
            )
        })
        .child(
            div()
                .opacity(0.)
                .group_hover(group, |style| style.opacity(1.))
                .child(
                    KitButton::new(SharedString::from(format!("actions-{}", session.agent_id)))
                        .ghost()
                        .with_size(Size::XSmall)
                        .size(px(24.))
                        .icon(IconName::Ellipsis)
                        .accessibility_label(s::with(s::SESSION_ACTIONS, "name", &session.name))
                        .dropdown_menu(move |popup, _, _| fill_menu(popup, &more, &more_page)),
                ),
        )
        .into_any_element()
}
