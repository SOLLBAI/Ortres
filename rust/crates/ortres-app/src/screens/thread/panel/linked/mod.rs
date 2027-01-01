//! The pull requests and issues linked to a thread (`ThreadPullRequestsPanel.tsx`).

mod dialog;
mod reference;
mod strings;
#[cfg(test)]
mod tests;

pub use dialog::open as open_link_dialog;
pub use strings::NONE_AVAILABLE;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::details::issues::Issues;
use super::details::pull_requests::{open_request, state_icon};
use super::details::request_rules as rules;
use crate::live::Live;
use crate::live::commands::{dispatch, notify_failure, now_ms};
use crate::screens::pull_requests::detail::model::relative_time;
use crate::screens::thread::git::place::Place;
use crate::screens::thread::page::ThreadContext;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// This part of the thread page (`thread/page.rs`), as a tab of its own.
pub fn part(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    Some(cx.new(|cx| LinkedItems::new(context, cx)).into())
}

/// Whether there is anything to open the tab for.
pub fn available(context: &Entity<ThreadContext>, cx: &App) -> bool {
    let place = Place::read(context.read(cx), cx);
    !pull_requests(&place).is_empty() || !issues(&place).is_empty()
}

fn list<'a>(place: &'a Place, name: &str) -> &'a [Value] {
    place
        .thread
        .as_ref()
        .and_then(|thread| thread.get(name)?.as_array())
        .map_or(&[][..], Vec::as_slice)
}

fn pull_requests(place: &Place) -> Vec<Value> {
    let links = list(place, "pullRequests");
    let shown = links
        .iter()
        .filter(|link| link["source"] != "stack-dismissed");
    rules::ordered(&shown.cloned().collect::<Vec<_>>())
}

/// The first open pull request of the thread.
pub fn open_pull_request(context: &ThreadContext, cx: &App) -> Option<Value> {
    let links = pull_requests(&Place::read(context, cx));
    links.into_iter().find(is_open)
}

fn issues(place: &Place) -> &[Value] {
    list(place, "issues")
}

fn is_open(link: &Value) -> bool {
    link["snapshot"]["state"]
        .as_str()
        .is_none_or(|state| state == "open")
}

struct LinkedItems {
    context: Entity<ThreadContext>,
    place: Place,
    links: Vec<Value>,
    issues: Entity<Issues>,
    scroll: ScrollHandle,
    _context: Subscription,
}

impl LinkedItems {
    fn new(context: Entity<ThreadContext>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            place: Place::default(),
            links: Vec::new(),
            issues: cx.new(|_| Issues::listing_all()),
            scroll: ScrollHandle::new(),
            _context: changed,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        self.place = Place::read(self.context.read(cx), cx);
        self.links = pull_requests(&self.place);
        let place = &self.place;
        self.issues.update(cx, |it, cx| it.follow(place, cx));
        cx.notify();
    }

    fn supports_watch(cx: &App) -> bool {
        let config = Live::get(cx).and_then(Live::server_config);
        config.is_some_and(|config| {
            config.pointer("/environment/capabilities/threadPullRequestWatch")
                == Some(&Value::Bool(true))
        })
    }

    /// Unlinks, or starts and stops the watch.
    fn change(
        &self,
        link: &Value,
        watching: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread_id) = self.context.read(cx).thread_id() else {
            return;
        };
        let mut command = json!({
            "type": "thread.pull-request.unlink",
            "threadId": thread_id,
            "host": link["host"],
            "repository": link["repository"],
            "number": link["number"],
        });
        let failed = match watching {
            Some(watching) => {
                command["type"] = json!("thread.pull-request.watch");
                command["watching"] = json!(watching);
                strings::WATCH_FAILED
            }
            None => strings::UNLINK_FAILED,
        };
        let handle = window.window_handle();
        dispatch(cx, command, move |_, answer, cx| {
            if let Err(error) = answer {
                notify_failure(handle, failed, &error, cx);
            }
        });
    }

    fn link_button(&self, id: &'static str) -> Button {
        let context = self.context.clone();
        let identity = self
            .place
            .project
            .as_ref()
            .and_then(|project| project.get("repositoryIdentity"))
            .filter(|identity| identity.is_object())
            .cloned();
        Button::new(id)
            .icon(Icon::new(IconName::Plus))
            .label(strings::LINK_PULL_REQUEST)
            .on_click(move |_, window, cx| {
                if let Some(thread_id) = context.read(cx).thread_id().map(str::to_owned) {
                    dialog::open(thread_id, identity.clone(), window, cx);
                }
            })
    }

    fn menu(&self, index: usize, link: &Value, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity().downgrade();
        let watching = link["watch"].is_object();
        let can_watch = Self::supports_watch(cx) && is_open(link);
        let name = strings::ACTIONS.replace("{number}", &link["number"].to_string());
        let link = link.clone();
        let project = self.place.project.as_ref().map(|row| row.id().to_owned());
        let context = self.context.clone();
        KitButton::new(("linked-actions", index))
            .ghost()
            .xsmall()
            .icon(Icon::new(IconName::Ellipsis))
            .accessibility_label(name)
            .dropdown_menu(move |menu, _, _| {
                let copied = link["url"].as_str().unwrap_or_default().to_owned();
                let (opened, project, context) = (link.clone(), project.clone(), context.clone());
                let mut menu = menu
                    .item(
                        PopupMenuItem::new(strings::COPY_LINK)
                            .icon(Icon::new(IconName::Link))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                            }),
                    )
                    .item(
                        PopupMenuItem::new(strings::OPEN)
                            .icon(Icon::new(IconName::ArrowUpRight))
                            .on_click(move |_, _, cx| {
                                open_request(&context, project.as_deref(), &opened, cx);
                            }),
                    );
                if can_watch {
                    let (view, link) = (view.clone(), link.clone());
                    let (label, icon) = if watching {
                        (strings::STOP_WATCHING, IconName::EyeOff)
                    } else {
                        (strings::WATCH, IconName::Eye)
                    };
                    menu = menu.item(PopupMenuItem::new(label).icon(Icon::new(icon)).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.change(&link, Some(!watching), window, cx);
                            });
                        },
                    ));
                }
                let (view, link) = (view.clone(), link.clone());
                let label = if link["source"] == "stack" {
                    strings::DISMISS
                } else {
                    strings::UNLINK
                };
                menu.item(
                    PopupMenuItem::new(label)
                        .icon(Icon::new(IconName::Unlink))
                        .on_click(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.change(&link, None, window, cx);
                            });
                        }),
                )
            })
    }

    fn row(&self, index: usize, link: &Value, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let snapshot = &link["snapshot"];
        let muted = theme.colors.muted_foreground;
        let state = rules::state(
            snapshot["state"].as_str(),
            snapshot["isDraft"] == Value::Bool(true),
        );
        let (icon, tone) = if snapshot.is_object() {
            state_icon(state, theme)
        } else {
            (IconName::GitPullRequest, muted)
        };
        let text = |name: &str| snapshot[name].as_str().filter(|text| !text.is_empty());
        let repository = link["repository"].as_str().unwrap_or_default().to_owned();
        let title = text("title").map_or_else(|| repository.clone(), str::to_owned);
        let number = format!("#{}", link["number"]);
        let branches = text("headBranch")
            .zip(text("baseBranch"))
            .map(|(head, base)| format!("{head} → {base}"));
        let author = snapshot["author"]["login"].as_str().map(str::to_owned);
        let updated = text("updatedAt").map(|at| relative_time(at, now_ms()));
        let counts = snapshot["additions"]
            .as_u64()
            .zip(snapshot["deletions"].as_u64());
        let watched = link["watch"].is_object() && is_open(link);
        let group = SharedString::from(format!("linked-{index}"));
        let project = self.place.project.as_ref().map(|row| row.id().to_owned());
        let (context, opened) = (self.context.clone(), link.clone());
        h_flex()
            .id(("linked-request", index))
            .group(group.clone())
            .w_full()
            .min_w_0()
            .items_start()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(theme.sizes.radius_md)
            .cursor_pointer()
            .hover(|row| row.bg(theme.colors.accent.opacity(0.6)))
            .on_click(move |_, _, cx| open_request(&context, project.as_deref(), &opened, cx))
            .child(
                Icon::new(icon)
                    .size(px(16.))
                    .flex_none()
                    .mt_0p5()
                    .text_color(tone),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            .text_sm()
                            .child(div().flex_none().text_color(muted).child(number))
                            .child(div().flex_1().min_w_0().truncate().child(title))
                            .when(watched, |line| {
                                line.child(
                                    Icon::new(IconName::Eye)
                                        .size(px(14.))
                                        .flex_none()
                                        .text_color(muted),
                                )
                            })
                            .children(counts.map(|(added, removed)| {
                                h_flex()
                                    .flex_none()
                                    .gap_1()
                                    .text_xs()
                                    .child(
                                        div()
                                            .text_color(theme.colors.success_foreground)
                                            .child(format!("+{added}")),
                                    )
                                    .child(
                                        div()
                                            .text_color(theme.colors.error_foreground)
                                            .child(format!("-{removed}")),
                                    )
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .text_size(theme.typography.text_2xs)
                            .text_color(muted)
                            .children(author)
                            .child(div().min_w_0().truncate().child(if snapshot.is_object() {
                                repository
                            } else {
                                strings::WAITING.to_owned()
                            }))
                            .children(branches.map(|it| div().min_w_0().truncate().child(it)))
                            .child(div().flex_1())
                            .children(updated),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .opacity(0.)
                    .group_hover(group, |actions| actions.opacity(1.))
                    // A press on the actions is not a press on the row.
                    .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                    .child(self.menu(index, link, cx)),
            )
            .into_any_element()
    }

    fn footer(&self, theme: &Theme) -> impl IntoElement {
        let linked = self.links.len();
        let open = self.links.iter().filter(|link| is_open(link)).count();
        let synced = self
            .links
            .iter()
            .filter_map(|link| link["snapshot"]["syncedAt"].as_str())
            .max();
        let mut summary = (linked > 0).then(|| {
            strings::COUNTS
                .replace("{open}", &open.to_string())
                .replace("{linked}", &linked.to_string())
        });
        if let (Some(summary), Some(at)) = (summary.as_mut(), synced) {
            let time = relative_time(at, now_ms());
            summary.push_str(" · ");
            summary.push_str(&strings::SYNCED.replace("{time}", &time));
        }
        h_flex()
            .flex_none()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1p5()
            .border_t_1()
            .border_color(theme.colors.border.opacity(0.6))
            .text_size(theme.typography.text_2xs)
            .text_color(theme.colors.muted_foreground)
            .child(div().min_w_0().truncate().children(summary))
            .child(
                self.link_button("linked-add")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs),
            )
    }
}

fn centered(theme: &Theme) -> Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_6()
        .text_center()
        .text_color(theme.colors.foreground)
}

impl Render for LinkedItems {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        if Live::get(cx).and_then(Live::server_config).is_none() {
            return centered(&theme)
                .id("linked-unavailable")
                .child(div().text_sm().child(strings::UNAVAILABLE))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(strings::NO_ENVIRONMENT),
                )
                .into_any_element();
        }
        let has_issues = !issues(&self.place).is_empty();
        if self.links.is_empty() && !has_issues {
            return centered(&theme)
                .id("linked-empty")
                .child(
                    Icon::new(IconName::Link)
                        .size(px(24.))
                        .text_color(muted.opacity(0.6)),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(strings::EMPTY),
                )
                .child(
                    div()
                        .max_w(px(240.))
                        .text_xs()
                        .text_color(muted)
                        .child(strings::EMPTY_HINT),
                )
                .child(
                    self.link_button("linked-first")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm),
                )
                .into_any_element();
        }
        let heading = |text: &'static str| {
            div()
                .px_2()
                .py_1()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(text)
        };
        let links = self.links.clone();
        let rows: Vec<_> = links
            .iter()
            .enumerate()
            .map(|(index, link)| self.row(index, link, &theme, cx))
            .collect();
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                v_flex()
                    .id("linked-items")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .p_1p5()
                    .when(has_issues, |list| {
                        list.child(heading(strings::ISSUES))
                            .child(self.issues.clone())
                            .when(!rows.is_empty(), |list| {
                                list.child(heading(strings::PULL_REQUESTS))
                            })
                    })
                    .children(rows),
            )
            .child(self.footer(&theme))
            .into_any_element()
    }
}
