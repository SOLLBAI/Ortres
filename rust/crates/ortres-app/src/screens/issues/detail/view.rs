//! How one issue is drawn.

use std::rc::Rc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::input::Escape;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Disableable, Icon, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::model::{Access, Comment, Detail, Event, Item, LinkedPullRequest};
use super::picker::PickerKind;
use super::strings as copy;
use super::{IssueScreen, Row};
use crate::screens::issues::model::{IssueRef, tracker_name};
use crate::screens::pull_requests::comment::reactions::{React, overlay, reaction_bar};
use crate::screens::pull_requests::detail::model::{
    Actor, Reaction, Reference, readable_failure, relative_time,
};
use crate::screens::pull_requests::detail::parts::{
    avatar, edit_button, icon, state_look, text_link,
};
use crate::screens::pull_requests::detail::{label_chip, now_ms, section_heading};
use crate::theme::Theme;
use crate::ui::markdown::{MarkdownOptions, markdown_view};
use crate::ui::{
    Alert, AlertVariant, Button, ButtonSize, ButtonVariant, Empty, Failed, IconButton, InputField,
    InputSize, Skeleton, ToastPosition, ToastStack,
};

impl IssueScreen {
    fn ago(&self, timestamp: &str) -> String {
        relative_time(timestamp, self.fixed_now.unwrap_or_else(now_ms))
    }

    fn unavailable(&self, cx: &mut Context<Self>) -> AnyElement {
        let empty = |title: &'static str| Empty::new("issue-unavailable").title(title);
        let content = if !self.connected {
            empty(copy::NOT_CONNECTED).into_any_element()
        } else if !self.can_read {
            empty(copy::NO_PERMISSION).into_any_element()
        } else if let Some(error) = &self.detail.error {
            Failed::new("issue-failed", copy::COULD_NOT_LOAD)
                .description(readable_failure(error, ""))
                .retry_label(copy::RETRY)
                .on_retry(cx.listener(|this, _, _, cx| this.load(cx)))
                .into_any_element()
        } else {
            empty(copy::COULD_NOT_LOAD).into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(content)
            .into_any_element()
    }

    fn loading(&self) -> AnyElement {
        let bar = |id: &'static str, width: f32, height: f32| {
            Skeleton::new(id).size(px(width), px(height))
        };
        div()
            .id("issue-loading")
            .aria_label(copy::LOADING_ISSUE)
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .bg(self.theme.colors.background)
            .child(bar("issue-loading-scope", 180., 14.))
            .child(bar("issue-loading-title", 420., 22.))
            .child(bar("issue-loading-meta", 240., 14.))
            .child(bar("issue-loading-text", 560., 120.))
            .into_any_element()
    }

    /// The scope and key, the state, and reading it again.
    fn crumbs(&self, detail: &Detail, access: &Access, cx: &mut Context<Self>) -> Div {
        let (glyph, color) = detail.state.look(&self.theme);
        let muted = self.theme.colors.muted_foreground;
        let url = detail.url.clone();
        let hint = copy::OPEN_ISSUE_ON
            .replace("{issue}", &detail.display_key)
            .replace("{provider}", &tracker_name(&detail.tracker));
        let key = text_link(
            "issue-key",
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(detail.display_key.clone())
                .child(icon(AssetIcon::ExternalLink, 10., color)),
            hint,
            move |_, _, cx| cx.open_url(&url),
        );
        let state = if access.states.is_empty() {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .font_weight(FontWeight::MEDIUM)
                .child(icon(glyph, 14., color))
                .child(detail.state.name.clone())
                .into_any_element()
        } else {
            let screen = cx.entity().downgrade();
            let theme = self.theme.clone();
            let states = access.states.clone();
            KitButton::new("issue-state")
                .secondary()
                .outline()
                .xsmall()
                .icon(Icon::new(glyph).text_color(color))
                .label(detail.state.name.clone())
                .dropdown_caret(true)
                .disabled(self.changing_state)
                .accessibility_label(copy::ISSUE_STATE.replace("{state}", &detail.state.name))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    for state in &states {
                        let (glyph, color) = state.look(&theme);
                        let (screen, name) = (screen.clone(), state.name.clone());
                        menu = menu.item(
                            PopupMenuItem::new(state.name.clone())
                                .icon(Icon::new(glyph).text_color(color))
                                .on_click(move |_, _, cx| {
                                    let _ = screen
                                        .update(cx, |this, cx| this.move_to(name.clone(), cx));
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
        };
        div()
            .flex()
            .h(px(28.))
            .min_w_0()
            .items_center()
            .gap_1()
            .text_xs()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted)
                    .child(detail.scope.clone()),
            )
            .child(
                key.flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color),
            )
            .child(div().flex_1())
            .child(state)
            .child(
                IconButton::new("issue-refresh", Icon::new(AssetIcon::RefreshCw))
                    .label(copy::REFRESH_ISSUE)
                    .size(ButtonSize::IconXs)
                    .variant(ButtonVariant::Ghost)
                    .loading(self.detail.pending)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
    }

    fn title_row(&self, detail: &Detail, access: &Access, cx: &mut Context<Self>) -> AnyElement {
        if let Some((state, _)) = &self.title {
            return div()
                .flex()
                .items_center()
                .gap_2()
                .mt_1()
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    this.title = None;
                    cx.stop_propagation();
                    this.changed(cx);
                }))
                .child(
                    div().flex_1().child(
                        InputField::new("issue-title-input", state.clone())
                            .size(InputSize::Sm)
                            .disabled(self.saving)
                            .aria_label(copy::ISSUE_TITLE),
                    ),
                )
                .child(
                    Button::new("issue-title-save")
                        .label(copy::SAVE)
                        .size(ButtonSize::Sm)
                        .disabled(self.saving)
                        .on_click(cx.listener(|this, _, _, cx| this.save_title(cx))),
                )
                .child(
                    Button::new("issue-title-cancel")
                        .label(copy::CANCEL)
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Outline)
                        .disabled(self.saving)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.title = None;
                            this.changed(cx);
                        })),
                )
                .into_any_element();
        }
        div()
            .group("issue-title")
            .flex()
            .items_start()
            .gap_1()
            .mt_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(detail.title.clone()),
            )
            .when(access.edit, |row| {
                row.child(edit_button(
                    "issue-edit-title",
                    copy::EDIT_TITLE,
                    "issue-title",
                    cx.listener(|this, _, window, cx| this.edit_title(window, cx)),
                ))
            })
            .into_any_element()
    }

    fn actor(&self, actor: Option<&Actor>) -> Div {
        let login = actor.map_or("ghost", |it| it.login.as_str()).to_owned();
        div()
            .flex()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .child(avatar(&self.theme, actor, 16.))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(self.theme.colors.foreground)
                    .child(login),
            )
    }

    fn meta(&self) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
    }

    fn head(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let access = detail.access(self.can_write);
        let muted = self.theme.colors.muted_foreground;
        let error = self.detail.error.as_ref().filter(|_| !self.detail.pending);
        let error = error.map(|error| {
            div().mt_2().child(
                Alert::new("issue-stale")
                    .variant(AlertVariant::Error)
                    .title(copy::COULD_NOT_REFRESH)
                    .description(readable_failure(error, "")),
            )
        });
        let closed = detail.closed_at.as_ref();
        let meta = self
            .meta()
            .mt_2()
            .min_h(px(20.))
            .child(self.actor(detail.author.as_ref()))
            .child("·")
            .child(copy::OPENED.replace("{when}", &self.ago(&detail.created_at)))
            .children(
                closed.map(|at| "· ".to_owned() + &copy::CLOSED.replace("{when}", &self.ago(at))),
            )
            .when(!detail.writable, |row| {
                row.child(format!("· {}", copy::READ_ONLY))
            });
        let row = |glyph: AssetIcon, label: &'static str| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .min_h(px(24.))
                .text_xs()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .w(px(96.))
                        .text_color(muted)
                        .child(icon(glyph, 14., muted))
                        .child(label),
                )
        };
        let none = || div().text_color(muted).child(copy::NONE);
        let labels = row(AssetIcon::Tag, copy::LABELS)
            .children(
                detail
                    .labels
                    .iter()
                    .map(|label| label_chip(&self.theme, "issue-label", label)),
            )
            .children(detail.labels.is_empty().then(none))
            .children(detail.capabilities.labels.then(|| {
                let refused = access.blocked.unwrap_or(copy::LABELS_TRIAGE);
                let refused = (!access.labels).then_some(refused);
                self.picker(PickerKind::Labels, refused, cx)
            }));
        let assignees = row(AssetIcon::Users, copy::ASSIGNEES)
            .children(detail.assignees.iter().map(|it| self.actor(Some(it))))
            .children(detail.assignees.is_empty().then(none))
            .children(detail.capabilities.assignees.then(|| {
                let refused = access.blocked.unwrap_or(copy::ASSIGNEES_TRIAGE);
                let refused = (!access.assignees).then_some(refused);
                self.picker(PickerKind::Assignees, refused, cx)
            }));
        div()
            .flex()
            .flex_col()
            .pb_1()
            .child(self.crumbs(detail, &access, cx))
            .children(error)
            .child(self.title_row(detail, &access, cx))
            .child(meta)
            .child(
                div()
                    .mt_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(labels)
                    .child(assignees),
            )
            .into_any_element()
    }

    fn section(
        &self,
        key: &'static str,
        title: String,
        cx: &mut Context<Self>,
    ) -> (bool, AnyElement) {
        let open = !self.folded.contains(key);
        let toggle = cx.listener(move |this, _, _, cx| this.toggle_fold(key, cx));
        let id = format!("issue-section-{key}");
        (open, section_heading(&self.theme, id, title, open, toggle))
    }

    fn markdown(&self, id: String, body: &str) -> impl IntoElement + use<> {
        let options = MarkdownOptions {
            cwd: Some(self.cwd.clone()),
            ..MarkdownOptions::default()
        };
        div().text_sm().child(markdown_view(
            SharedString::from(id),
            body.to_owned(),
            options,
        ))
    }

    fn reactions(
        &self,
        subject: &str,
        reactions: Option<&Vec<Reaction>>,
        can_react: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let shown = overlay(reactions?, subject, &self.reactions);
        let (screen, target) = (cx.entity().downgrade(), subject.to_owned());
        let react: React = Rc::new(move |content, reacted, cx| {
            let _ = screen.update(cx, |this, cx| {
                this.react(target.clone(), content, reacted, cx);
            });
        });
        reaction_bar(subject, &shown, can_react, &react)
    }

    fn description(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let access = detail.access(self.can_write);
        let (open, heading) = self.section("description", copy::DESCRIPTION.to_owned(), cx);
        let editable = access.edit && self.body.is_none();
        let head = div()
            .group("issue-description")
            .flex()
            .items_center()
            .child(heading)
            .children(editable.then(|| {
                edit_button(
                    "issue-edit-description",
                    copy::EDIT_DESCRIPTION,
                    "issue-description",
                    cx.listener(|this, _, window, cx| this.edit_body(window, cx)),
                )
            }));
        let shell = div().flex().flex_col().gap_2().child(head);
        if let Some(editor) = &self.body {
            return shell.child(editor.view.clone()).into_any_element();
        }
        if !open {
            return shell.into_any_element();
        }
        let body = if detail.body.trim().is_empty() {
            copy::NO_DESCRIPTION
        } else {
            &detail.body
        };
        shell
            .child(self.markdown("issue-description".to_owned(), body))
            .children(self.reactions("", detail.reactions.as_ref(), access.react, cx))
            .into_any_element()
    }

    fn linked(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let (open, heading) = self.section("linked", copy::LINKED_PULL_REQUESTS.to_owned(), cx);
        div()
            .flex()
            .flex_col()
            .child(heading)
            .when(open, |shell| {
                shell.children(
                    detail
                        .linked_pull_requests
                        .iter()
                        .map(|link| self.linked_row(link, &detail.scope)),
                )
            })
            .into_any_element()
    }

    fn linked_row(&self, link: &LinkedPullRequest, scope: &str) -> AnyElement {
        let colors = self.theme.colors;
        let look = state_look(&self.theme, &link.state, link.is_draft);
        let number = if link.repository.eq_ignore_ascii_case(scope) {
            format!("#{}", link.number)
        } else {
            format!("{}#{}", link.repository, link.number)
        };
        let route = self.pull_request_route(&link.repository, link.number);
        div()
            .id(SharedString::from(format!(
                "issue-linked-{}-{}",
                link.repository, link.number
            )))
            .role(Role::Button)
            .aria_label(format!("{}, {number}, {}", link.title, look.label))
            .tab_index(0)
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(6.))
            .rounded(self.theme.sizes.radius_md)
            .cursor_pointer()
            .hover(|row| row.bg(colors.accent))
            .focus_visible(|row| row.bg(colors.accent))
            .on_click(move |_, _, cx| crate::shell::navigate(route.clone(), cx))
            .child(icon(look.icon, 16., look.color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(link.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(if link.closes_issue {
                        format!("{} · {number}", copy::CLOSES_THIS_ISSUE)
                    } else {
                        number
                    }),
            )
            .into_any_element()
    }

    fn pull_request_route(&self, repository: &str, number: u64) -> String {
        let reference = self.reference.clone().unwrap_or_default();
        Reference {
            project_id: reference.project_id,
            host: reference.host,
            repository: repository.to_owned(),
            number,
        }
        .route()
    }

    fn comment(&self, comment: &Comment, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let when = self.ago(&comment.created_at);
        let when = match comment.url.clone() {
            Some(url) => {
                let id = format!("issue-comment-link-{}", comment.id);
                text_link(id, when.clone(), when, move |_, _, cx| cx.open_url(&url))
                    .into_any_element()
            }
            None => when.into_any_element(),
        };
        let can_react = detail.access(self.can_write).react;
        let colors = self.theme.colors;
        div()
            .flex()
            .flex_col()
            .rounded(self.theme.sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .overflow_hidden()
            .child(
                self.meta()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.muted.opacity(0.25))
                    .child(self.actor(comment.author.as_ref()))
                    .child(copy::COMMENTED)
                    .child(when),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .child(self.markdown(format!("issue-comment-{}", comment.id), &comment.body))
                    .children(self.reactions(
                        &comment.id,
                        comment.reactions.as_ref(),
                        can_react,
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn event(&self, event: &Event) -> AnyElement {
        let (before, named, after) = event.sentence();
        let named = named.map(|named| match &event.reference {
            Some(source) => {
                let route = if source.kind == "pull-request" {
                    self.pull_request_route(&source.repository, source.number)
                } else {
                    IssueRef {
                        scope: source.repository.clone(),
                        key: source.number.to_string(),
                        ..self.reference.clone().unwrap_or_default()
                    }
                    .route()
                };
                text_link(
                    format!("issue-event-source-{}", event.id),
                    named.clone(),
                    named,
                    move |_, _, cx| crate::shell::navigate(route.clone(), cx),
                )
                .into_any_element()
            }
            None => div().min_w_0().truncate().child(named).into_any_element(),
        });
        self.meta()
            .px_1()
            .child(self.actor(event.actor.as_ref()))
            .child("·")
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .child(SharedString::from(before))
                    .children(named)
                    .child(SharedString::from(after)),
            )
            .child(format!("· {}", self.ago(&event.created_at)))
            .into_any_element()
    }

    fn row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let (Some(row), Some(detail)) = (
            self.rows.rows.get(index).cloned(),
            self.detail.value.clone(),
        ) else {
            return gpui_kit::Empty.into_any_element();
        };
        let content = match row {
            Row::Head => self.head(&detail, cx),
            Row::Description => self.description(&detail, cx),
            Row::LinkedPullRequests => self.linked(&detail, cx),
            Row::ActivityHead => {
                let title = match detail.comment_count {
                    0 => copy::ACTIVITY.to_owned(),
                    count => copy::ACTIVITY_COUNT.replace("{count}", &count.to_string()),
                };
                self.section("activity", title, cx).1
            }
            Row::Older => div()
                .flex()
                .pb_3()
                .child(
                    Button::new("issue-older")
                        .label(if self.loading_older {
                            copy::LOADING
                        } else {
                            copy::LOAD_OLDER_COMMENTS
                        })
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Outline)
                        .disabled(self.loading_older || self.detail.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.load_older(cx))),
                )
                .into_any_element(),
            Row::Write => self.composer(&detail, cx),
            Row::Item(item) => {
                let content = match &item {
                    Item::Comment(id) => self
                        .comments
                        .iter()
                        .find(|it| it.id == *id)
                        .map(|comment| self.comment(comment, &detail, cx)),
                    Item::Event(id) => detail
                        .events
                        .iter()
                        .find(|it| it.id == *id)
                        .map(|event| self.event(event)),
                };
                div().pb_3().children(content).into_any_element()
            }
        };
        div().w_full().px_4().child(content).into_any_element()
    }

    /// The box that writes a comment, or why this reader cannot.
    fn composer(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let access = detail.access(self.can_write);
        let shell = div().flex().flex_col().gap_2().pt_2().pb_6();
        if !access.comment {
            return shell
                .text_sm()
                .text_color(self.theme.colors.muted_foreground)
                .child(access.blocked.unwrap_or(copy::CANNOT_COMMENT))
                .into_any_element();
        }
        self.form.update(cx, |form, _| form.set_cwd(&self.cwd));
        let empty = self.composer.read(cx).value(cx).trim().is_empty();
        let locked = self.posting || self.changing_state;
        let other_end = detail.other_end(&access).map(|state| {
            let label = match (state.category == "closed", empty) {
                (true, true) => copy::CLOSE_ISSUE,
                (true, false) => copy::CLOSE_WITH_COMMENT,
                (false, true) => copy::REOPEN_ISSUE,
                (false, false) => copy::REOPEN_WITH_COMMENT,
            };
            let (glyph, _) = state.look(&self.theme);
            let name = state.name.clone();
            Button::new("issue-end-from-comment")
                .label(label)
                .icon(glyph)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .disabled(locked)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if empty {
                        this.move_to(name.clone(), cx);
                    } else {
                        this.post_comment(Some(name.clone()), window, cx);
                    }
                }))
        });
        let send = Button::new("issue-post-comment")
            .label(if self.posting {
                copy::POSTING_COMMENT
            } else {
                copy::COMMENT
            })
            .size(ButtonSize::Sm)
            .disabled(empty || locked)
            .on_click(cx.listener(|this, _, window, cx| this.post_comment(None, window, cx)));
        shell
            .child(self.form.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .children(other_end)
                    .child(send),
            )
            .into_any_element()
    }
}

impl Render for IssueScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let Some(detail) = self.detail.value.clone() else {
            return if self.connected && self.detail.pending {
                self.loading()
            } else {
                self.unavailable(cx)
            };
        };
        let mut toasts = ToastStack::new("issue-toasts", ToastPosition::BottomRight);
        for toast in self.toasts.toasts() {
            toasts = toasts.toast(toast.clone());
        }
        let has_toasts = !self.toasts.toasts().is_empty();
        let rows = list(
            self.rows.state.clone(),
            cx.processor(|this: &mut Self, index: usize, _, cx| this.row(index, cx)),
        );
        div()
            .id("issue")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(div().flex_1().min_h_0().pt_2().child(rows.size_full()))
            .children(has_toasts.then(|| div().absolute().bottom_4().right_4().child(toasts)))
            .into_any_element()
    }
}
