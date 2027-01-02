//! One card of the board, its menu and the drag that moves it in the queue.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::board::{Card, Person, Tone};
use super::strings as s;
use super::{TeamTasks, draw_person};
use crate::screens::agents::kit::pressable;
use crate::screens::agents::strings::{SHOW_LESS, with};
use crate::screens::agents::workspace::cards::Stage;
use crate::screens::agents::workspace::queue::Change;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// A waiting card on its way to another place in To do.
#[derive(Clone)]
struct Dragged {
    task: String,
    title: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        div()
            .w(px(256.))
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .text_color(theme.colors.foreground)
            .px_3()
            .py(px(10.))
            .shadow_md()
            .text_xs()
            .child(div().truncate().child(self.title.clone()))
    }
}

/// What a card's menu shows, read when it opens.
struct CardMenu {
    card: Card,
    inline: bool,
    waiting: usize,
    /// The member the card is for, then whoever is free, then the others.
    send_to: Vec<Person>,
    workers: Vec<Person>,
    view: WeakEntity<TeamTasks>,
}

impl CardMenu {
    fn item(
        &self,
        label: impl Into<SharedString>,
        icon: IconName,
        act: impl Fn(&mut TeamTasks, &mut Context<TeamTasks>) + 'static,
    ) -> PopupMenuItem {
        let view = self.view.clone();
        PopupMenuItem::new(label)
            .icon(icon)
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |view, cx| act(view, cx));
            })
    }

    fn fill(
        &self,
        mut menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let id = self.card.task_id.clone();
        if let Some(queued) = &self.card.queued {
            menu = self.queue_items(menu, queued.urgent, queued.pool.clone(), window, cx);
        }
        if !self.inline && self.card.can_send {
            let id = id.clone();
            menu = menu.item(
                self.item(s::SEND, IconName::Send, move |view, cx| {
                    view.send(&id, cx);
                })
                .accessibility_label(send_words(&self.card)),
            );
        }
        if !self.inline && self.card.can_complete {
            let id = id.clone();
            menu = menu.item(
                self.item(s::MARK_DONE, IconName::CircleCheck, move |view, cx| {
                    view.complete(&id, cx);
                }),
            );
        }
        if !self.inline && self.card.can_return {
            let id = id.clone();
            menu = menu.item(
                self.item(s::RETURN_TO_TODO, IconName::Undo2, move |view, cx| {
                    view.take_back(&id, cx);
                }),
            );
        }
        if let Some(number) = self.card.can_remove {
            menu = menu.item(
                self.item(s::REMOVE, IconName::Trash, move |view, cx| {
                    view.change(Change::RemoveCard(number), cx);
                })
                .danger(),
            );
        }
        menu
    }

    fn queue_items(
        &self,
        menu: PopupMenu,
        urgent: bool,
        pool: Option<String>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let id = self.card.task_id.clone();
        let place = self.card.place.unwrap_or(1);
        let (send_to, view, task) = (self.send_to.clone(), self.view.clone(), id.clone());
        let menu = menu.submenu_with_icon(
            Some(IconName::Send.into()),
            s::SEND_NOW_TO,
            window,
            cx,
            move |mut menu, _, _| {
                if send_to.is_empty() {
                    menu = menu.item(PopupMenuItem::new(s::NO_MEMBERS).disabled(true));
                }
                for person in &send_to {
                    let (view, task) = (view.clone(), task.clone());
                    let (member, shown) = (person.id.clone(), person.clone());
                    menu = menu.item(
                        PopupMenuItem::element(move |_, cx| {
                            let theme = Theme::installed(cx);
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(draw_person(&shown, theme))
                                .child(format!("@{}", shown.name))
                        })
                        .on_click(move |_, _, cx| {
                            let change = Change::Send {
                                task: task.clone(),
                                member: member.clone(),
                            };
                            let _ = view.update(cx, |view, cx| view.change(change, cx));
                        }),
                    );
                }
                menu
            },
        );
        let (workers, view, task) = (self.workers.clone(), self.view.clone(), id.clone());
        let menu = menu.submenu_with_icon(
            Some(IconName::Users.into()),
            s::WHO_MAY_TAKE,
            window,
            cx,
            move |mut menu, _, _| {
                let nobody = (None, s::MANAGER_ASSIGNS.to_owned());
                let members = workers
                    .iter()
                    .map(|worker| (Some(worker.id.clone()), format!("@{}", worker.name)));
                for (member, label) in std::iter::once(nobody).chain(members) {
                    let (view, task) = (view.clone(), task.clone());
                    menu = menu.item(PopupMenuItem::new(label).checked(member == pool).on_click(
                        move |_, _, cx| {
                            let change = Change::Assign {
                                task: task.clone(),
                                member: member.clone(),
                            };
                            let _ = view.update(cx, |view, cx| view.change(change, cx));
                        },
                    ));
                }
                menu
            },
        );
        let move_to = |label, icon, position: usize| {
            let task = id.clone();
            self.item(label, icon, move |view, cx| {
                let task = task.clone();
                view.change(Change::Reorder { task, position }, cx);
            })
        };
        let (urgent_task, removed) = (id.clone(), id.clone());
        let (star, words) = if urgent {
            (IconName::StarFill, s::NOT_URGENT)
        } else {
            (IconName::Star, s::MARK_URGENT)
        };
        menu.separator()
            .item(
                move_to(s::MOVE_UP, IconName::ArrowUp, place.saturating_sub(1))
                    .disabled(place <= 1),
            )
            .item(
                move_to(s::MOVE_DOWN, IconName::ArrowDown, place + 1)
                    .disabled(place >= self.waiting),
            )
            .item(self.item(words, star, move |view, cx| {
                let task = urgent_task.clone();
                view.change(
                    Change::Urgent {
                        task,
                        urgent: !urgent,
                    },
                    cx,
                );
            }))
            .separator()
            .item(
                self.item(s::REMOVE, IconName::Trash, move |view, cx| {
                    let task = removed.clone();
                    view.change(Change::Remove { task }, cx);
                })
                .danger(),
            )
    }
}

impl TeamTasks {
    fn send(&mut self, task: &str, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| workspace.send_task(task, cx));
    }

    fn complete(&mut self, task: &str, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| workspace.complete_task(task, cx));
    }

    fn take_back(&mut self, task: &str, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| workspace.take_card_back(task, cx));
    }

    fn menu(&self, card: &Card, inline: bool, cx: &Context<Self>) -> Option<AnyElement> {
        let has_menu = card.queued.is_some()
            || card.can_remove.is_some()
            || (!inline && (card.can_send || card.can_complete || card.can_return));
        if !has_menu {
            return None;
        }
        let pool = card.queued.as_ref().and_then(|queued| queued.pool.clone());
        let mut send_to = self.board.workers.clone();
        send_to.sort_by_key(|worker| {
            (
                Some(&worker.id) != pool.as_ref(),
                !self.board.free.contains(&worker.id),
            )
        });
        let menu = CardMenu {
            card: card.clone(),
            inline,
            waiting: self.board.waiting,
            send_to,
            workers: self.board.workers.clone(),
            view: cx.weak_entity(),
        };
        Some(
            KitButton::new(SharedString::from(format!("card-menu-{}", card.task_id)))
                .ghost()
                .with_size(Size::XSmall)
                .icon(IconName::Ellipsis)
                .accessibility_label(with(s::ACTIONS_FOR, "title", &card.title))
                .dropdown_menu(move |popup, window, cx| menu.fill(popup, window, cx))
                .into_any_element(),
        )
    }

    pub(super) fn draw_card(
        &mut self,
        stage: Stage,
        index: usize,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx).clone();
        let Some(card) = self.board.columns[stage as usize].get(index) else {
            return Empty.into_any_element();
        };
        let colors = &theme.colors;
        let inline = stage == Stage::NeedsYou;
        let done = card.tone == Tone::Done;
        let details: Vec<AnyElement> = card
            .lines
            .iter()
            .map(|(line, most)| {
                div()
                    .when_some(*most, |this, most| this.line_clamp(most).text_ellipsis())
                    .child(line.clone())
                    .into_any_element()
            })
            .collect();
        let small = theme.typography.text_3xs;
        let id = card.task_id.clone();
        let key_id = id.clone();
        let selection = self.selected_card.as_deref() == Some(id.as_str());
        let open = pressable(SharedString::from(format!("task-details-{id}")), &theme)
            .w_full()
            .rounded(theme.sizes.radius_sm)
            .aria_label(with(s::OPEN_DETAILS, "title", &card.title))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_detail(&id, window, cx);
            }))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    this.open_detail(&key_id, window, cx);
                }
            }))
            .child(
                div()
                    .mt(px(2.))
                    .line_clamp(2)
                    .text_ellipsis()
                    .font_weight(FontWeight::MEDIUM)
                    .text_xs()
                    .line_height(relative(1.375))
                    .when(done, |this| this.text_color(colors.muted_foreground))
                    .child(card.title.clone()),
            )
            .child(draw_holder(card, &theme));
        let highlight = colors.primary.opacity(0.55);
        let over = colors.muted_foreground.opacity(0.55);
        let body = div()
            .id(SharedString::from(format!("card-{}", card.task_id)))
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(if selection { highlight } else { colors.border })
            .hover(move |style| style.border_color(if selection { highlight } else { over }))
            .bg(colors.card)
            .px_3()
            .py(px(10.))
            .shadow_xs()
            .child(self.draw_top(card, inline, &theme, cx))
            .child(open)
            .when(!details.is_empty(), |this| {
                this.child(
                    div()
                        .mt_1()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .text_size(small)
                        .line_height(px(14.))
                        .text_color(colors.muted_foreground)
                        .children(details),
                )
            })
            .when(
                inline && (card.can_send || card.can_complete || card.can_return),
                |this| this.child(self.draw_actions(card, cx)),
            );
        let body = match (&card.queued, card.place) {
            (Some(_), Some(place)) => {
                let dragged = Dragged {
                    task: card.task_id.clone(),
                    title: card.title.clone().into(),
                };
                let target = colors.primary.opacity(0.5);
                body.cursor_grab()
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<Dragged>(move |style, _, _, _| style.border_color(target))
                    .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                        let task = dragged.task.clone();
                        this.change(
                            Change::Reorder {
                                task,
                                position: place,
                            },
                            cx,
                        );
                    }))
            }
            _ => body,
        };
        div().pb(px(6.)).child(body).into_any_element()
    }

    /// The numbers over the title, and the menu.
    fn draw_top(&self, card: &Card, inline: bool, theme: &Theme, cx: &Context<Self>) -> Div {
        div()
            .min_h(px(20.))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(theme.typography.text_3xs)
            .line_height(px(14.))
            .text_color(theme.colors.muted_foreground)
            .child(
                div()
                    .id("status")
                    .role(Role::Image)
                    .aria_label(card.status)
                    .tooltip(crate::screens::agents::kit::hint(card.status))
                    .flex_none()
                    .size_2()
                    .rounded_full()
                    .bg(card.tone.dot(theme)),
            )
            .children(card.place.map(|place| {
                div()
                    .id("place")
                    .aria_label(with(s::PLACE, "place", &place.to_string()))
                    .mr(px(2.))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.colors.foreground)
                    .child(place.to_string())
            }))
            .children(card.number.map(|number| {
                div()
                    .font_family(theme.typography.code_font_family.clone())
                    .child(format!("#{number}"))
            }))
            .children(card.issue.as_ref().map(|issue| {
                div()
                    .id(SharedString::from(format!("task-github-{}", card.task_id)))
                    .role(Role::Image)
                    .aria_label(format!("GitHub issue #{}", issue.number))
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(Icon::new(IconName::Github).size(px(13.)))
                    .child(format!("#{}", issue.number))
            }))
            .children(
                card.part_of
                    .clone()
                    .map(|parent| div().min_w_0().truncate().child(parent)),
            )
            .when(card.sub_cards > 0, |this| {
                this.child(div().flex_none().child(with(
                    s::SUB_CARDS,
                    "count",
                    &card.sub_cards.to_string(),
                )))
            })
            .child(div().flex_1())
            .children(self.menu(card, inline, cx))
    }

    fn draw_actions(&self, card: &Card, cx: &mut Context<Self>) -> Div {
        let button = |name: &str, label, spoken: SharedString, icon| {
            Button::new(format!("{name}-{}", card.task_id))
                .label(label)
                .aria_label(spoken)
                .icon(icon)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Micro)
        };
        let (done, back) = (card.task_id.clone(), card.task_id.clone());
        let sent = card.task_id.clone();
        div()
            .mt(px(6.))
            .flex()
            .flex_wrap()
            .justify_end()
            .gap_1()
            .when(card.can_send, |this| {
                this.child(
                    button("send", s::SEND, send_words(card).into(), IconName::Send)
                        .on_click(cx.listener(move |this, _, _, cx| this.send(&sent, cx))),
                )
            })
            .when(card.can_complete, |this| {
                this.child(
                    button(
                        "done",
                        s::MARK_DONE,
                        s::MARK_AS_DONE.into(),
                        IconName::CircleCheck,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.complete(&done, cx))),
                )
            })
            .when(card.can_return, |this| {
                this.child(
                    button("return", s::RETURN, s::TAKE_BACK.into(), IconName::Undo2)
                        .on_click(cx.listener(move |this, _, _, cx| this.take_back(&back, cx))),
                )
            })
    }

    /// What the member answered, folded to a few lines until opened.
    pub(super) fn draw_answers(
        &self,
        card: &Card,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let colors = &theme.colors;
        let open = self.opened.contains(&card.task_id);
        card.answers
            .iter()
            .enumerate()
            .map(|(index, (heading, words, show))| {
                let id = card.task_id.clone();
                let foreground = colors.foreground;
                let icon = if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                };
                div()
                    .mt_2()
                    .pl_4()
                    .children(heading.map(|heading| {
                        div()
                            .text_size(theme.typography.text_4xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.muted_foreground)
                            .child(heading)
                    }))
                    .child(
                        div()
                            .mt_1()
                            .rounded(theme.sizes.radius_md)
                            .bg(colors.muted.opacity(0.5))
                            .px_2()
                            .py(px(6.))
                            .text_size(theme.typography.text_3xs)
                            .line_height(relative(1.625))
                            .text_color(colors.muted_foreground)
                            .child(
                                div()
                                    .when(!open, |this| this.line_clamp(3).text_ellipsis())
                                    .child(words.clone()),
                            ),
                    )
                    .child(
                        div().flex().child(
                            pressable(SharedString::from(format!("answer-{index}-{id}")), theme)
                                .aria_expanded(open)
                                .mt_1()
                                .flex()
                                .items_center()
                                .gap(px(2.))
                                .text_size(theme.typography.text_4xs)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(colors.muted_foreground)
                                .hover(move |style| style.text_color(foreground))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.opened.remove(&id) {
                                        this.opened.insert(id.clone());
                                    }
                                    this.follow_rows();
                                    cx.notify();
                                }))
                                .child(if open { SHOW_LESS } else { *show })
                                .child(Icon::new(icon).size(px(12.))),
                        ),
                    )
            })
            .collect()
    }
}

fn send_words(card: &Card) -> String {
    let name = card.owner.as_ref().map_or("", |owner| owner.name.as_str());
    with(s::SEND_TASK_TO, "name", name)
}

/// Who has the card, or who may take it, and what they are doing with it.
fn draw_holder(card: &Card, theme: &Theme) -> Div {
    let colors = &theme.colors;
    let holder = div().flex_1().min_w_0().flex().items_center().gap(px(6.));
    let holder = match &card.owner {
        Some(owner) => holder.child(draw_person(owner, theme)).child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.foreground)
                .child(owner.name.clone()),
        ),
        None => holder
            .child(
                div()
                    .flex_none()
                    .size_4()
                    .rounded_full()
                    .border_1()
                    .border_dashed()
                    .border_color(colors.muted_foreground.opacity(0.5)),
            )
            .child(div().truncate().child(card.holder.clone())),
    };
    div()
        .mt_2()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(theme.typography.text_3xs)
        .text_color(colors.muted_foreground)
        .child(holder)
        .when(card.urgent, |this| {
            this.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .text_color(colors.warning_foreground)
                    .child(Icon::new(IconName::StarFill).size(px(12.)))
                    .child(s::URGENT),
            )
        })
}
