//! Screen A4 (Agents: the Tasks tab). `board.rs` says what is on the board; this follows the
//! workspace and draws it.

pub mod board;
mod card;
mod detail;
mod proposals;
mod single;
mod strings;
pub use strings::column;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::board::{Board, DONE_SHOWN, Person, Tone};
use self::strings as s;
use super::fields::controls::{Block, Choice};
use super::kit::{self, AvatarSize, Rows, pressable};
use super::strings::with;
use super::workspace::cards::Stage;
use super::workspace::document::some_text;
use super::workspace::queue::Change;
use super::workspace::{Conversation, Workspace};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, SelectOption};

pub const SCREEN_ID: &str = "A4";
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
    card: Option<u64>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyView> {
    Some(match conversation {
        Conversation::Team(id) => {
            let (workspace, id) = (workspace.clone(), id.clone());
            cx.new(|cx| {
                let mut view = TeamTasks::new(workspace, id, window, cx);
                if let Some(number) = card {
                    view.reveal_card(number);
                }
                view
            })
            .into()
        }
        Conversation::Agent(id) => {
            let (workspace, id) = (workspace.clone(), id.clone());
            cx.new(|cx| single::AgentTasks::new(workspace, id, cx))
                .into()
        }
    })
}

impl Tone {
    fn dot(self, theme: &Theme) -> Hsla {
        match self {
            Self::Idle => theme.colors.muted_foreground.opacity(0.5),
            Self::Running => theme.colors.info,
            Self::NeedsYou => theme.colors.warning,
            Self::Failed => theme.colors.error,
            Self::Done => theme.colors.success,
        }
    }
}

/// The form that adds one card to To do (`QueueAddForm`).
struct AddForm {
    task: Block,
    member: Choice,
    picked: String,
    urgent: bool,
    _submit: Subscription,
}

pub struct TeamTasks {
    workspace: Entity<Workspace>,
    team: String,
    board: Board,
    columns: [Rows; 5],
    board_scroll: ScrollHandle,
    selected_card: Option<String>,
    detail_focus: FocusHandle,
    detail_scroll: ScrollHandle,
    /// Only this member's cards are shown.
    member: Option<String>,
    all_done: bool,
    adding: Option<AddForm>,
    /// Cards whose answer is unfolded.
    opened: HashSet<String>,
    _workspace: Subscription,
}

impl TeamTasks {
    pub fn new(
        workspace: Entity<Workspace>,
        team: String,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe(&workspace, |this, _, cx| this.read(cx));
        let mut this = Self {
            workspace,
            team,
            board: Board::default(),
            columns: std::array::from_fn(|_| Rows::new(ListAlignment::Top)),
            board_scroll: ScrollHandle::new(),
            selected_card: None,
            detail_focus: cx.focus_handle(),
            detail_scroll: ScrollHandle::new(),
            member: None,
            all_done: false,
            adding: None,
            opened: HashSet::new(),
            _workspace: follow,
        };
        this.read(cx);
        this
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.read(cx);
        let branch = |thread: &str| {
            workspace
                .thread(thread)
                .and_then(|thread| some_text(thread, "branch"))
                .map(str::to_owned)
        };
        self.board = board::board(
            workspace.doc(),
            &self.team,
            self.member.as_deref(),
            &branch,
            workspace.can_edit(),
        );
        if self.selected_card.as_ref().is_some_and(|id| {
            !self
                .board
                .columns
                .iter()
                .flatten()
                .any(|card| card.task_id == *id)
        }) {
            self.selected_card = None;
        }
        self.follow_rows();
        cx.notify();
    }

    fn reveal_card(&mut self, number: u64) {
        let Some((column, row, id)) =
            self.board
                .columns
                .iter()
                .enumerate()
                .find_map(|(column, cards)| {
                    cards
                        .iter()
                        .position(|card| card.number == Some(number))
                        .map(|row| (column, row, cards[row].task_id.clone()))
                })
        else {
            return;
        };
        if column == Stage::Done as usize && row >= DONE_SHOWN {
            self.all_done = true;
            self.follow_rows();
        }
        self.opened.insert(id);
        self.board_scroll.scroll_to_item(column);
        self.columns[column].state.scroll_to(ListOffset {
            item_ix: row,
            offset_in_item: px(0.),
        });
    }

    fn follow_rows(&mut self) {
        for (stage, rows) in Stage::ALL.into_iter().zip(&mut self.columns) {
            let cards = &self.board.columns[stage as usize];
            let shown = if stage == Stage::Done && !self.all_done {
                cards.len().min(DONE_SHOWN)
            } else {
                cards.len()
            };
            rows.follow(
                cards[..shown]
                    .iter()
                    .map(|card| card.task_id.clone())
                    .collect(),
            );
        }
    }

    fn change(&mut self, change: Change, cx: &mut Context<Self>) {
        let team = self.team.clone();
        self.workspace.update(cx, |workspace, cx| {
            workspace.change_queue(&team, &change, cx);
        });
    }

    fn start_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            return;
        }
        let task = Block::new("", s::WHAT_TO_DO, window, cx, |_: &mut Self, _, _, cx| {
            cx.notify();
        });
        task.state.update(cx, |state, cx| {
            state.set_submit_on_enter(true, cx);
            state.focus(window, cx);
        });
        let submit = cx.subscribe_in(&task.state, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.add(window, cx);
            }
        });
        let member = Choice::new(false, window, cx, |this: &mut Self, value, _, cx| {
            if let Some(form) = &mut this.adding {
                form.picked = value.to_owned();
            }
            cx.notify();
        });
        self.adding = Some(AddForm {
            task,
            member,
            picked: String::new(),
            urgent: false,
            _submit: submit,
        });
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.adding else {
            return;
        };
        let task = form.task.state.read(cx).value().trim().to_owned();
        if task.is_empty() {
            return;
        }
        let change = Change::Add {
            task,
            member: Some(form.picked.clone()).filter(|id| !id.is_empty()),
            urgent: std::mem::take(&mut form.urgent),
        };
        form.task.follow("", window, cx);
        self.change(change, cx);
    }

    fn draw_header(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let colors = &theme.colors;
        let Board { done, count, .. } = self.board;
        let share = if count == 0 {
            0.
        } else {
            done as f32 / count as f32
        };
        let progress = div()
            .w(px(176.))
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .line_height(px(16.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(with(
                        &with(s::DONE_OF, "done", &done.to_string()),
                        "count",
                        &count.to_string(),
                    )),
            )
            .child(
                div()
                    .h(px(4.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(colors.muted)
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(colors.success)
                            .w(relative(share)),
                    ),
            );
        // Not `flex_1`: the chips move to their own row before they stack one per row.
        let owners = div()
            .flex_grow(1.)
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .when(self.board.owners.len() > 1, |this| {
                this.children(
                    self.board
                        .owners
                        .iter()
                        .map(|(person, held)| self.draw_owner(person, *held, theme, cx)),
                )
            });
        div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .gap_y_2()
            .border_b_1()
            .border_color(colors.border)
            .px_3()
            .py_2()
            .child(progress)
            .child(owners)
            .when(self.workspace.read(cx).can_edit(), |this| {
                this.child(
                    Button::new("tasks-add")
                        .label(s::ADD_CARD)
                        .icon(IconName::Plus)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, window, cx| this.start_adding(window, cx))),
                )
            })
    }

    /// Pick a member to see only their cards; pick them again to see everyone's.
    fn draw_owner(
        &self,
        person: &Person,
        held: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = &theme.colors;
        let selected = self.member.as_ref() == Some(&person.id);
        let id = person.id.clone();
        let accent = colors.accent.opacity(0.6);
        pressable(SharedString::from(format!("tasks-of-{id}")), theme)
            .aria_label(person.name.clone())
            .aria_selected(selected)
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded_full()
            .py(px(2.))
            .pl(px(2.))
            .pr_2()
            .text_size(theme.typography.text_3xs)
            .line_height(px(14.))
            .map(|this| {
                if selected {
                    this.border_color(colors.primary.opacity(0.5))
                        .bg(colors.primary.opacity(0.1))
                        .text_color(colors.foreground)
                } else {
                    this.border_color(colors.border)
                        .text_color(colors.muted_foreground)
                        .hover(move |style| style.bg(accent))
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.member = if this.member.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id.clone())
                };
                this.read(cx);
            }))
            .child(draw_person(person, theme))
            .child(
                div()
                    .max_w(px(96.))
                    .truncate()
                    .child(format!("@{}", person.name)),
            )
            .child(div().opacity(0.7).child(held.to_string()))
            .into_any_element()
    }

    fn draw_form(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colors = &theme.colors;
        let mut options = vec![SelectOption::new("", s::MANAGER_ASSIGNS)];
        options.extend(
            self.board
                .workers
                .iter()
                .map(|worker| SelectOption::new(worker.id.clone(), format!("@{}", worker.name))),
        );
        let form = self.adding.as_mut()?;
        let empty = form.task.state.read(cx).value().trim().is_empty();
        let member = form
            .member
            .show(options, &form.picked, s::MANAGER_ASSIGNS, window, cx)
            .accessibility_label(s::MEMBER_POOL);
        let star = if form.urgent {
            Icon::new(IconName::StarFill).text_color(colors.warning_foreground)
        } else {
            Icon::new(IconName::Star)
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .mb(px(6.))
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.card)
                .p_2()
                .shadow_xs()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        cx.stop_propagation();
                        this.adding = None;
                        cx.notify();
                    }
                }))
                .child(form.task.field("tasks-new", s::QUEUE_TASK, px(52.)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().flex_1().min_w_0().child(member))
                        .child(
                            IconButton::new("tasks-new-urgent", star)
                                .label(s::URGENT)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::IconXs)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(form) = &mut this.adding {
                                        form.urgent = !form.urgent;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap_1()
                        .child(
                            Button::new("tasks-new-cancel")
                                .label(super::strings::CANCEL)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.adding = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("tasks-new-add")
                                .label(s::ADD)
                                .size(ButtonSize::Xs)
                                .disabled(empty)
                                .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    fn draw_column(
        &self,
        stage: Stage,
        form: Option<AnyElement>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let colors = &theme.colors;
        let cards = self.board.columns[stage as usize].len();
        let capped = stage == Stage::Done && !self.all_done && cards > DONE_SHOWN;
        let empty = cards == 0 && form.is_none();
        let accent = colors.accent.opacity(0.6);
        div()
            .id(s::column(stage))
            .role(Role::Group)
            .aria_label(s::column(stage))
            .flex_1()
            .flex_basis(px(0.))
            .min_w(px(272.))
            .min_h_0()
            .flex()
            .flex_col()
            .rounded(theme.sizes.radius_xl)
            .bg(colors.muted.opacity(0.4))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .pt_2()
                    .pb(px(6.))
                    .text_size(theme.typography.text_4xs)
                    .line_height(px(8.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.muted_foreground)
                    .child(s::column(stage))
                    .child(cards.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .px(px(6.))
                    .pb(px(6.))
                    .children(form)
                    .when(empty, |this| {
                        this.child(
                            div()
                                .px_1()
                                .py_2()
                                .text_center()
                                .text_size(theme.typography.text_4xs)
                                .text_color(colors.muted_foreground.opacity(0.6))
                                .child(if stage == Stage::Checking {
                                    s::NOTHING_TO_CHECK
                                } else {
                                    s::NOTHING_HERE
                                }),
                        )
                    })
                    .when(cards > 0, |this| {
                        let rows = self.columns[stage as usize].state.clone();
                        this.child(
                            list(
                                rows,
                                cx.processor(move |this: &mut Self, index: usize, window, cx| {
                                    this.draw_card(stage, index, window, cx)
                                }),
                            )
                            .flex_1()
                            .min_h_0(),
                        )
                    })
                    .when(capped, |this| {
                        this.child(
                            pressable("tasks-show-all", theme)
                                .w_full()
                                .rounded(theme.sizes.radius_md)
                                .py_1()
                                .text_center()
                                .text_size(theme.typography.text_4xs)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.muted_foreground)
                                .hover(move |style| style.bg(accent))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.all_done = true;
                                    this.follow_rows();
                                    cx.notify();
                                }))
                                .child(with(s::SHOW_ALL, "count", &cards.to_string())),
                        )
                    }),
            )
    }
}

/// `AgentAvatar` at its smallest size.
fn draw_person(person: &Person, theme: &Theme) -> AnyElement {
    kit::avatar(
        &person.name,
        &person.color,
        person.avatar.as_deref(),
        AvatarSize::Xs,
        false,
        theme,
    )
}

impl Render for TeamTasks {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let form = self.draw_form(&theme, window, cx);
        let hint = (self.board.count == 0).then(|| {
            let workspace = self.workspace.read(cx);
            let doc = workspace.doc();
            super::workspace::document::group(doc, &self.team)
                .and_then(super::workspace::document::manager_id)
                .and_then(|id| super::workspace::document::agent(doc, id))
                .map_or_else(
                    || s::NO_CARDS.to_owned(),
                    |lead| {
                        with(
                            s::NO_CARDS_FROM,
                            "name",
                            super::workspace::document::text(lead, "name"),
                        )
                    },
                )
        });
        let mut form = form;
        let columns: Vec<Stateful<Div>> = Stage::ALL
            .into_iter()
            .map(|stage| {
                let form = if stage == Stage::Todo {
                    form.take()
                } else {
                    None
                };
                self.draw_column(stage, form, &theme, cx)
            })
            .collect();
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(theme.colors.foreground)
            .children(self.draw_proposals(&theme, cx))
            .child(self.draw_header(&theme, cx))
            .children(hint.map(|hint| {
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px_3()
                    .pt_3()
                    .text_size(theme.typography.text_3xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(Icon::new(IconName::ListChecks).size(px(14.)))
                    .child(hint)
            }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .id("tasks-board")
                                    .size_full()
                                    .flex()
                                    .gap_2()
                                    .overflow_x_scroll()
                                    .track_scroll(&self.board_scroll)
                                    .p_3()
                                    .children(columns),
                            )
                            .child(
                                Scrollbar::horizontal(&self.board_scroll)
                                    .id("tasks-board-horizontal-scrollbar")
                                    .mode(ScrollbarMode::Always),
                            ),
                    )
                    .children(self.draw_detail(&theme, cx)),
            )
    }
}
