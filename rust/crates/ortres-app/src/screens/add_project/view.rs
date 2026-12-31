//! How the dialog is drawn.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::component::input::{MoveDown, MoveUp};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AddProjectDialog, Source, Step, model, strings};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField, Spinner, SpinnerSize, Switch};

const ROW: f32 = 36.0;
const LIST: f32 = 288.0;

fn header(theme: &Theme, title: String, description: Option<String>) -> Div {
    v_flex()
        .gap_1()
        .pr_8()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(description.map(|description| {
            div()
                .text_sm()
                .text_color(theme.colors.muted_foreground)
                .child(description)
        }))
}

fn footer() -> Div {
    h_flex().w_full().justify_end().gap_2()
}

fn note(theme: &Theme, message: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(message.into())
}

fn waiting(theme: &Theme, message: &'static str) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(Spinner::new("add-project-waiting").size(SpinnerSize::Sm))
        .child(message)
}

/// A bordered list, as the web dialog's machine and folder lists.
fn list(theme: &Theme) -> Div {
    v_flex()
        .w_full()
        .overflow_hidden()
        .rounded(theme.sizes.radius_md)
        .border_1()
        .border_color(theme.colors.border)
}

fn row(
    theme: &Theme,
    id: impl Into<ElementId>,
    icon: IconName,
    title: SharedString,
    detail: Option<SharedString>,
    highlighted: bool,
    disabled: bool,
) -> Stateful<Div> {
    let muted = theme.colors.muted_foreground;
    let accent = theme.colors.accent;
    h_flex()
        .id(id)
        .w_full()
        .gap_2p5()
        .px_3()
        .py_2()
        .text_sm()
        .when(highlighted, |row| row.bg(accent))
        .when(disabled, |row| row.opacity(0.64))
        .when(!disabled, |row| {
            row.cursor_pointer().hover(move |row| row.bg(accent))
        })
        .child(Icon::new(icon).size(px(16.)).text_color(muted))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .children(
                    detail.map(|detail| div().truncate().text_xs().text_color(muted).child(detail)),
                ),
        )
}

fn chevron(theme: &Theme) -> Icon {
    Icon::new(IconName::ChevronRight)
        .size(px(14.))
        .text_color(theme.colors.muted_foreground)
}

impl AddProjectDialog {
    fn folders(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let rows = self.rows(cx);
        let count = rows.len();
        let empty = self
            .listing
            .as_ref()
            .is_some_and(|listing| listing.entries.is_empty());
        let status = if !self.connected {
            Some(waiting(theme, strings::CONNECTING))
        } else if self.asked.is_some() {
            Some(waiting(theme, strings::LOADING))
        } else if let Some(error) = &self.listing_error {
            Some(note(theme, error.clone()).text_color(theme.colors.error_foreground))
        } else {
            empty.then(|| note(theme, strings::NO_FOLDERS))
        };
        let folders = uniform_list(
            "add-project-folders",
            count,
            cx.processor({
                let theme = theme.clone();
                move |this, range: std::ops::Range<usize>, _, cx| {
                    let rows = this.rows(cx);
                    range
                        .filter_map(|index| {
                            let (name, _) = rows.get(index)?;
                            let icon = if name == ".." {
                                IconName::CornerLeftUp
                            } else {
                                IconName::Folder
                            };
                            let lit = this.highlight == Some(index);
                            let row = row(
                                &theme,
                                ("folder", index),
                                icon,
                                name.clone(),
                                None,
                                lit,
                                false,
                            )
                            .h(px(ROW))
                            .child(chevron(&theme))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.open_folder(index, window, cx);
                                },
                            ));
                            Some(row)
                        })
                        .collect::<Vec<_>>()
                }
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .h(px((ROW * count as f32).min(LIST)));
        list(theme).h(px(LIST)).child(folders).children(status)
    }

    fn machine(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let detail = if self.connected {
            strings::THIS_COMPUTER
        } else {
            strings::NOT_CONNECTED
        };
        let machine = row(
            theme,
            "machine",
            IconName::Monitor,
            self.label().to_owned().into(),
            Some(detail.into()),
            self.highlight.is_some(),
            !self.connected,
        )
        .child(chevron(theme))
        .when(self.connected, |row| {
            row.on_click(cx.listener(|this, _, window, cx| this.show(Step::Folder, window, cx)))
        });
        vec![
            header(
                theme,
                strings::ADD_PROJECT.to_owned(),
                Some(strings::WHERE.to_owned()),
            )
            .into_any_element(),
            list(theme).child(machine).into_any_element(),
            footer()
                .child(
                    Button::new("add-project-sources")
                        .label(strings::CLONE_OR_CREATE)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show(Step::Sources, window, cx);
                        })),
                )
                .child(
                    Button::new("add-project-cancel")
                        .label(strings::CANCEL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                )
                .into_any_element(),
        ]
    }

    fn back_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("add-project-back")
            .label(strings::BACK)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
    }

    fn folder(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let label = if self.busy {
            strings::ADDING
        } else {
            strings::ADD_PROJECT
        };
        vec![
            header(
                theme,
                strings::ADD_PROJECT_ON.replace("{label}", self.label()),
                Some(strings::PICK_FOLDER.to_owned()),
            )
            .into_any_element(),
            InputField::new("add-project-path", self.input.clone()).into_any_element(),
            self.folders(theme, cx).into_any_element(),
            footer()
                .child(self.back_button(cx))
                .child(
                    Button::new("add-project-add")
                        .label(label)
                        .size(ButtonSize::Sm)
                        .disabled(!self.can_add(cx))
                        .on_click(cx.listener(|this, _, _, cx| this.add_folder(cx))),
                )
                .into_any_element(),
        ]
    }

    fn source_list(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let rows = self
            .sources()
            .into_iter()
            .enumerate()
            .map(|(at, source)| {
                let (icon, title, detail, missing) = match source {
                    Source::New => (
                        IconName::FolderGit2,
                        strings::NEW_PROJECT.to_owned(),
                        strings::NEW_PROJECT_DESCRIPTION.to_owned(),
                        None,
                    ),
                    Source::Folder => (
                        IconName::FolderPlus,
                        strings::LOCAL_FOLDER.to_owned(),
                        strings::LOCAL_FOLDER_DESCRIPTION.to_owned(),
                        None,
                    ),
                    Source::Url => (
                        IconName::Link,
                        strings::GIT_URL.to_owned(),
                        strings::GIT_URL_DESCRIPTION.to_owned(),
                        None,
                    ),
                    Source::Host(host, missing) => (
                        IconName::FolderGit2,
                        strings::SOURCE_REPOSITORY.replace("{source}", host.picker_label),
                        strings::CLONE_SOURCE
                            .replace("{source}", host.picker_label)
                            .replace("{hint}", host.path_hint),
                        missing,
                    ),
                };
                let ready = missing.is_none();
                let item = row(
                    theme,
                    ("source", at),
                    icon,
                    title.into(),
                    Some(detail.into()),
                    self.highlight == Some(at),
                    false,
                )
                .border_b_1()
                .border_color(theme.colors.border);
                match missing {
                    Some(hint) => item.child(
                        Button::new(format!("source-setup-{at}"))
                            .label(strings::SETUP_REQUIRED)
                            .variant(ButtonVariant::WarningOutline)
                            .size(ButtonSize::Micro)
                            .tooltip(hint)
                            .on_click(cx.listener(|this, _, _, cx| {
                                crate::shell::navigate("/settings/source-control", cx);
                                this.close(cx);
                            })),
                    ),
                    None => item.child(chevron(theme)),
                }
                .when(!ready, |item| item.cursor_default())
                .when(ready, |item| {
                    item.on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_source(at, window, cx);
                    }))
                })
            })
            .collect::<Vec<_>>();
        vec![
            header(theme, strings::ADD_PROJECT.to_owned(), None).into_any_element(),
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.muted_foreground)
                .child(strings::SOURCES)
                .into_any_element(),
            list(theme)
                .id("add-project-source-list")
                .max_h(px(400.))
                .overflow_y_scroll()
                .children(rows)
                .into_any_element(),
            footer()
                .child(
                    Button::new("add-project-cancel")
                        .label(strings::CANCEL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                )
                .into_any_element(),
        ]
    }

    fn repository(
        &self,
        theme: &Theme,
        kind: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let title = match kind.and_then(model::host_by_kind) {
            None => strings::GIT_URL.to_owned(),
            Some(host) => strings::SOURCE_REPOSITORY.replace("{source}", host.picker_label),
        };
        let (action, hint) = match kind {
            None => (strings::CONTINUE, strings::ENTER_URL_HINT),
            Some(_) => (strings::LOOKUP, strings::ENTER_PATH_HINT),
        };
        let label = if self.busy { strings::WORKING } else { action };
        let ready = self.connected && !self.busy && !self.value(cx).trim().is_empty();
        vec![
            header(theme, title, None).into_any_element(),
            InputField::new("add-project-repository", self.input.clone()).into_any_element(),
            note(theme, hint).into_any_element(),
            footer()
                .child(self.back_button(cx))
                .child(
                    Button::new("add-project-lookup")
                        .label(label)
                        .size(ButtonSize::Sm)
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _, window, cx| this.lookup(window, cx))),
                )
                .into_any_element(),
        ]
    }

    fn destination(
        &self,
        theme: &Theme,
        picked: &super::Picked,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let muted = theme.colors.muted_foreground;
        let allowed = self.can_clone(cx);
        let label = if self.busy {
            strings::CLONING
        } else {
            strings::CLONE
        };
        let ready = self.connected && !self.busy && allowed && !self.value(cx).trim().is_empty();
        let link = if picked.web_url.is_empty() {
            picked.url.clone()
        } else {
            picked.web_url.clone()
        };
        let summary = v_flex()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(muted)
                    .child(strings::REPOSITORY),
            )
            .child(div().truncate().text_sm().child(picked.title.clone()))
            .child(div().truncate().text_xs().text_color(muted).child(link));
        let mut parts = vec![
            summary.into_any_element(),
            InputField::new("add-project-destination", self.input.clone()).into_any_element(),
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(strings::SELECT_WHERE)
                .into_any_element(),
            self.folders(theme, cx).into_any_element(),
            note(
                theme,
                if allowed {
                    strings::CHOOSE_DESTINATION
                } else {
                    strings::CLONE_PERMISSION
                },
            )
            .into_any_element(),
            footer()
                .child(self.back_button(cx))
                .child(
                    Button::new("add-project-clone")
                        .label(label)
                        .size(ButtonSize::Sm)
                        .disabled(!ready)
                        .on_click(cx.listener(|this, _, _, cx| this.clone_repository(cx))),
                )
                .into_any_element(),
        ];
        parts.insert(
            0,
            header(theme, strings::CLONE.to_owned(), None).into_any_element(),
        );
        parts
    }

    fn new_project(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let muted = theme.colors.muted_foreground;
        let name = self.value(cx).trim().to_owned();
        let root = self.new_projects_root().unwrap_or_default().to_owned();
        let preview = model::new_project_path(&root, &name);
        let (title, line) = if name.is_empty() {
            (
                strings::NEW_PROJECT.to_owned(),
                strings::GOES_IN.replace("{root}", &root),
            )
        } else {
            (name.clone(), strings::CREATES.replace("{path}", &preview))
        };
        let summary = h_flex()
            .gap_2p5()
            .child(
                Icon::new(IconName::FolderGit2)
                    .size(px(16.))
                    .text_color(muted),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(title))
                    .child(div().truncate().text_xs().text_color(muted).child(line)),
            );
        let publish = self.publish_target().map(|target| {
            let several = self.publish_targets().len() > 1;
            let title = if several {
                strings::CREATE_REPOSITORY.to_owned()
            } else {
                strings::CREATE_REPOSITORY_ON.replace("{host}", target.host.label)
            };
            let detail = if name.is_empty() {
                target
                    .owner
                    .clone()
                    .unwrap_or_else(|| strings::YOUR_ACCOUNT.replace("{host}", target.host.label))
            } else {
                let folder = model::project_title(&preview);
                match &target.owner {
                    Some(owner) => format!("{owner}/{folder}"),
                    None => folder,
                }
            };
            let hosts = several.then(|| {
                h_flex()
                    .gap_1()
                    .children(self.publish_targets().iter().map(|it| {
                        let kind = it.host.kind;
                        let chosen = kind == target.host.kind;
                        Button::new(format!("publish-host-{kind}"))
                            .label(it.host.label)
                            .variant(if chosen {
                                ButtonVariant::Secondary
                            } else {
                                ButtonVariant::Ghost
                            })
                            .size(ButtonSize::Xs)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.publish_kind = Some(kind);
                                cx.notify();
                            }))
                    }))
            });
            let view = cx.weak_entity();
            v_flex()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child(strings::OPTIONS),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().child(title))
                                .child(div().truncate().text_xs().text_color(muted).child(detail)),
                        )
                        .child(
                            Switch::new("add-project-publish")
                                .checked(self.publish)
                                .disabled(self.busy)
                                .on_change(move |on, _, cx| {
                                    let on = *on;
                                    let _ = view.update(cx, |this, cx| {
                                        this.publish = on;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .children(hosts)
        });
        let existing = row(
            theme,
            "add-existing",
            IconName::FolderPlus,
            strings::ADD_EXISTING.into(),
            Some(strings::ADD_EXISTING_DESCRIPTION.into()),
            false,
            false,
        )
        .child(chevron(theme))
        .on_click(cx.listener(|this, _, window, cx| this.show(Step::Sources, window, cx)));
        let label = if self.busy {
            strings::CREATING
        } else {
            strings::CREATE
        };
        let mut parts = vec![
            header(theme, strings::NEW_PROJECT.to_owned(), None).into_any_element(),
            InputField::new("add-project-name", self.input.clone()).into_any_element(),
            summary.into_any_element(),
        ];
        parts.extend(publish.map(IntoElement::into_any_element));
        parts.push(list(theme).child(existing).into_any_element());
        parts.push(
            footer()
                .child(self.back_button(cx))
                .child(
                    Button::new("add-project-create")
                        .label(label)
                        .size(ButtonSize::Sm)
                        .disabled(!self.can_create(cx))
                        .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
                )
                .into_any_element(),
        );
        parts
    }
}

impl Render for AddProjectDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let parts = match self.step.clone() {
            Step::Machine => self.machine(&theme, cx),
            Step::Folder => self.folder(&theme, cx),
            Step::Sources => self.source_list(&theme, cx),
            Step::Repository(kind) => self.repository(&theme, kind, cx),
            Step::Destination(picked) => self.destination(&theme, &picked, cx),
            Step::New => self.new_project(&theme, cx),
        };
        v_flex()
            .id("add-project")
            .track_focus(&self.focus)
            .w_full()
            .gap_3()
            .text_color(theme.colors.foreground)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.step_highlight(false, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.step_highlight(true, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !matches!(this.step, Step::Machine | Step::Sources) {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "up" => this.step_highlight(false, cx),
                    "down" => this.step_highlight(true, cx),
                    "enter" => {
                        this.enter(false, window, cx);
                        true
                    }
                    _ => false,
                };
            }))
            .children(parts)
    }
}
