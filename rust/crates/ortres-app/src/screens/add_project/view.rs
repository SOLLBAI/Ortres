//! How the dialog is drawn.

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Backspace, IndentInline, MoveDown, MoveUp};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AddProjectDialog, Source, Step, model, strings};
use crate::live::ssh::SshTarget;
use crate::screens::thread::git::machine;
use crate::theme::Theme;
use crate::ui::{
    Alert, Button, ButtonSize, ButtonVariant, IconButton, InputField, InputSize, Spinner,
    SpinnerSize, Switch,
};

const ROW: f32 = 37.0;
const PALETTE_ROW: f32 = 32.0;
const LIST: f32 = 288.0;

fn muted(theme: &Theme) -> Hsla {
    theme.colors.muted_foreground
}

/// `DialogHeader`, `DialogPanel` and `DialogFooter`.
fn dialog(
    theme: &Theme,
    title: String,
    description: impl Into<SharedString>,
    panel: Vec<AnyElement>,
    footer: Vec<AnyElement>,
) -> Div {
    v_flex()
        .child(
            v_flex()
                .gap_2()
                .p_6()
                .pb_3()
                .pr_12()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(muted(theme))
                        .child(description.into()),
                ),
        )
        .child(v_flex().gap_4().px_6().pt_1().pb_6().children(panel))
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .px_6()
                .py_4()
                .border_t_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.muted.opacity(0.72))
                // The dialog does not clip its children to its corners.
                .rounded_b(theme.sizes.radius_2xl - px(1.))
                .children(footer),
        )
}

fn waiting(theme: &Theme, message: &'static str) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(muted(theme))
        .child(Spinner::new("add-project-waiting").size(SpinnerSize::Sm))
        .child(message)
}

/// A bordered list, as the web dialog's machine and folder lists.
fn bordered(theme: &Theme) -> Div {
    v_flex()
        .w_full()
        .overflow_hidden()
        .rounded(theme.sizes.radius_md)
        .border_1()
        .border_color(theme.colors.border)
}

/// `PickerRow`
fn picker_row(
    theme: &Theme,
    id: impl Into<ElementId>,
    icon: IconName,
    title: SharedString,
    detail: Option<Div>,
    highlighted: bool,
    disabled: bool,
) -> Stateful<Div> {
    let accent = theme.colors.accent;
    h_flex()
        .id(id)
        .role(Role::ListBoxOption)
        .aria_label(title.clone())
        .aria_selected(highlighted)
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
        .child(Icon::new(icon).size(px(16.)))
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
                .children(detail),
        )
        .child(
            Icon::new(IconName::ChevronRight)
                .size(px(14.))
                .text_color(muted(theme)),
        )
}

/// A row of the command palette.
fn item(
    theme: &Theme,
    id: impl Into<ElementId>,
    icon: IconName,
    title: SharedString,
    detail: Option<SharedString>,
    highlighted: bool,
) -> Stateful<Div> {
    let lit = theme.colors.foreground.opacity(0.09);
    h_flex()
        .id(id)
        .w_full()
        .flex_shrink_0()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded(theme.sizes.radius_sm)
        .role(Role::Button)
        .aria_label(title.clone())
        .aria_selected(highlighted)
        .tab_index(0)
        .cursor_pointer()
        .focus_visible(move |row| row.bg(lit))
        .when(highlighted, |row| row.bg(lit))
        .hover(move |row| row.bg(lit))
        .child(Icon::new(icon).size(px(16.)).text_color(muted(theme)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().truncate().text_sm().child(title))
                .children(detail.map(|detail| {
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(muted(theme))
                        .child(detail)
                })),
        )
}

fn group_label(theme: &Theme, label: &'static str) -> Div {
    div()
        .px_2()
        .py_1p5()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(muted(theme))
        .child(label)
}

fn empty(theme: &Theme, message: impl Into<SharedString>) -> Div {
    div()
        .py_10()
        .px_4()
        .text_center()
        .text_sm()
        .text_color(muted(theme))
        .child(message.into())
}

fn kbd(theme: &Theme) -> Div {
    h_flex()
        .h_5()
        .min_w_5()
        .justify_center()
        .px_1()
        .rounded(theme.sizes.radius_sm)
        .bg(theme.colors.foreground.opacity(0.08))
        .text_xs()
        .text_color(theme.colors.foreground)
}

fn hint(theme: &Theme, key: &'static str, label: &'static str) -> Div {
    h_flex().gap_1().child(kbd(theme).child(key)).child(label)
}

/// `CommandFooter`
fn hints(theme: &Theme, action: Option<&'static str>, back: bool) -> Div {
    let arrow = |icon| kbd(theme).child(Icon::new(icon).size(px(12.)));
    h_flex()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1p5()
        .px_3()
        .py_2p5()
        .border_t_1()
        .border_color(theme.colors.foreground.opacity(0.07))
        .bg(theme.colors.foreground.opacity(0.025))
        .rounded_b(theme.sizes.radius_2xl - px(1.))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(muted(theme))
        .child(
            h_flex()
                .gap_1()
                .child(arrow(IconName::ArrowUp))
                .child(arrow(IconName::ArrowDown))
                .child(strings::NAVIGATE),
        )
        .children(action.map(|action| hint(theme, "Enter", action)))
        .when(back, |footer| {
            footer.child(hint(theme, "Backspace", strings::BACK))
        })
        .child(hint(theme, "Esc", strings::CLOSE))
}

impl AddProjectDialog {
    /// The folder rows of the dialog (`PickerRow`) or of the palette.
    fn folders(&self, theme: &Theme, palette: bool, cx: &mut Context<Self>) -> AnyElement {
        let count = self.rows(cx).len();
        let height = if palette { PALETTE_ROW } else { ROW };
        uniform_list(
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
                            let id = ("folder", index);
                            let row = if palette {
                                item(&theme, id, icon, name.clone(), None, lit)
                            } else {
                                picker_row(&theme, id, icon, name.clone(), None, lit, false)
                                    .border_b_1()
                                    .border_color(theme.colors.border)
                            };
                            Some(row.h(px(height)).on_click(cx.listener(
                                move |this, _, window, cx| this.open_folder(index, window, cx),
                            )))
                        })
                        .collect::<Vec<_>>()
                }
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .h(px((height * count as f32).min(LIST)))
        .into_any_element()
    }

    /// What the folder list says besides its rows.
    fn folder_status(&self, theme: &Theme) -> Option<Div> {
        let none = self
            .listing
            .as_ref()
            .is_some_and(|listing| listing.entries.is_empty());
        let note = |message: String, color| {
            div()
                .px_3()
                .py_2()
                .text_xs()
                .text_color(color)
                .child(message)
        };
        if !self.connected {
            Some(waiting(theme, strings::CONNECTING))
        } else if self.asked.is_some() {
            Some(waiting(theme, strings::LOADING))
        } else if let Some(error) = &self.listing_error {
            Some(note(error.clone(), theme.colors.error_foreground))
        } else {
            none.then(|| note(strings::NO_FOLDERS.to_owned(), muted(theme)))
        }
    }

    fn machine(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let machines = self
            .machines(cx)
            .into_iter()
            .enumerate()
            .map(|(at, machine)| {
                let (dot, detail) = match (machine.connected, machine.primary) {
                    (true, true) => (theme.colors.success, strings::THIS_COMPUTER),
                    (true, false) => (theme.colors.success, strings::CONNECTED),
                    (false, _) => (muted(theme), strings::NOT_CONNECTED),
                };
                let status = h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(muted(theme))
                    .child(div().size_1p5().rounded_full().bg(dot))
                    .child(detail);
                let icon = machine::icon(machine.kind());
                let is_lit = self.highlight == Some(at);
                picker_row(
                    theme,
                    ("machine", at),
                    icon,
                    machine.label.into(),
                    Some(status),
                    is_lit,
                    !machine.connected,
                )
                .when(at > 0, |row| {
                    row.border_t_1().border_color(theme.colors.border)
                })
                .when(machine.connected, |row| {
                    row.on_click(
                        cx.listener(move |this, _, window, cx| this.pick_machine(at, window, cx)),
                    )
                })
                .test_support()
                .into_any_element()
            });
        let machines: Vec<AnyElement> = machines.collect();
        let known = machines.len();
        let hosts = self
            .new_hosts(cx)
            .into_iter()
            .enumerate()
            .map(|(at, host)| {
                let at = known + at;
                let target = SshTarget::from(&host).display();
                let detail = div()
                    .truncate()
                    .text_xs()
                    .text_color(muted(theme))
                    .child(strings::SSH_HOST.replace("{target}", &target));
                picker_row(
                    theme,
                    ("machine", at),
                    IconName::Terminal,
                    host.alias.into(),
                    Some(detail),
                    self.highlight == Some(at),
                    false,
                )
                .border_t_1()
                .border_color(theme.colors.border)
                .on_click(cx.listener(move |this, _, window, cx| this.pick_machine(at, window, cx)))
                .test_support()
                .into_any_element()
            });
        let hosts: Vec<AnyElement> = hosts.collect();
        // The web's `max-h-80`.
        let list = bordered(theme)
            .id("add-project-machines")
            .max_h(px(320.))
            .overflow_y_scroll()
            .children(machines)
            .children(hosts);
        let error = self.ssh_error.clone().map(|error| {
            Alert::error("add-project-ssh-error")
                .description(error)
                .into_any_element()
        });
        let note = self.offers_ssh(cx).then(|| {
            div()
                .text_xs()
                .text_color(muted(theme))
                .child(strings::SSH_NOTE)
                .into_any_element()
        });
        let panel = error
            .into_iter()
            .chain([list.into_any_element()])
            .chain(note);
        dialog(
            theme,
            strings::ADD_PROJECT.to_owned(),
            strings::WHERE,
            panel.collect(),
            vec![
                Button::new("add-project-sources")
                    .label(strings::CLONE_OR_CREATE)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.show(Step::Sources, window, cx);
                    }))
                    .into_any_element(),
                Button::new("add-project-cancel")
                    .label(strings::CANCEL)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
                    .into_any_element(),
            ],
        )
    }

    fn connecting(&self, theme: &Theme, target: &SshTarget, cx: &mut Context<Self>) -> Div {
        let host = &target.alias;
        dialog(
            theme,
            strings::CONNECTING_TO.replace("{host}", host),
            strings::INSTALLS.replace("{host}", host),
            vec![
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(muted(theme))
                    .child(Spinner::new("add-project-connecting").size(SpinnerSize::Md))
                    .child(div().truncate().child(target.display()))
                    .into_any_element(),
            ],
            vec![
                Button::new("add-project-back")
                    .label(strings::BACK)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
                    .into_any_element(),
            ],
        )
    }

    fn folder(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let label = if self.busy {
            strings::ADDING
        } else {
            strings::ADD_PROJECT
        };
        let list = bordered(theme)
            .h(px(LIST))
            .child(self.folders(theme, false, cx))
            .children(self.folder_status(theme));
        dialog(
            theme,
            strings::ADD_PROJECT_ON.replace("{label}", self.label()),
            strings::PICK_FOLDER,
            vec![
                InputField::new("add-project-path", self.input.clone())
                    .size(InputSize::Compact)
                    .into_any_element(),
                list.into_any_element(),
            ],
            vec![
                Button::new("add-project-back")
                    .label(strings::BACK)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
                    .into_any_element(),
                Button::new("add-project-add")
                    .label(label)
                    .size(ButtonSize::Sm)
                    .disabled(!self.can_add(cx))
                    .on_click(cx.listener(|this, _, _, cx| this.add_folder(cx)))
                    .into_any_element(),
            ],
        )
    }

    /// The palette's input with its leading icon and its submit button.
    fn input_row(&self, theme: &Theme, submit: Option<Button>, cx: &mut Context<Self>) -> Div {
        let leading = if self.step == Step::Sources {
            Icon::new(IconName::Search)
                .size(px(16.))
                .text_color(muted(theme))
                .into_any_element()
        } else {
            IconButton::new("add-project-back", IconName::ArrowLeft)
                .label(strings::BACK)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
                .on_click(cx.listener(|this, _, window, cx| this.back(window, cx)))
                .into_any_element()
        };
        h_flex()
            .gap_1()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(leading)
            .child(
                div().flex_1().min_w_0().child(
                    InputField::new("add-project-query", self.input.clone())
                        .size(InputSize::Lg)
                        .borderless(),
                ),
            )
            .children(submit)
    }

    fn submit(&self, label: &'static str, ready: bool) -> Button {
        Button::new("add-project-submit")
            .label(format!("{label}  Enter"))
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .disabled(!ready)
    }

    fn source_list(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let selected = self.highlight.unwrap_or_default();
        let rows = self
            .shown_sources(cx)
            .into_iter()
            .enumerate()
            .map(|(at, source)| {
                let title: SharedString = source.title().into();
                let (icon, detail, missing) = match source {
                    Source::New => (
                        IconName::FolderGit2,
                        strings::NEW_PROJECT_DESCRIPTION.to_owned(),
                        None,
                    ),
                    Source::Folder => (
                        IconName::FolderPlus,
                        strings::LOCAL_FOLDER_DESCRIPTION.to_owned(),
                        None,
                    ),
                    Source::Url => (
                        IconName::Link,
                        strings::GIT_URL_DESCRIPTION.to_owned(),
                        None,
                    ),
                    Source::Host(host, missing) => (
                        IconName::FolderGit2,
                        strings::CLONE_SOURCE
                            .replace("{source}", host.picker_label)
                            .replace("{hint}", host.path_hint),
                        missing,
                    ),
                };
                let row = item(
                    theme,
                    ("source", at),
                    icon,
                    title,
                    Some(detail.into()),
                    selected == at,
                );
                match missing {
                    Some(hint) => row.cursor_default().child(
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
                    None => row.on_click(cx.listener(move |this, _, window, cx| {
                        this.pick_source(at, window, cx);
                    })),
                }
            })
            .collect::<Vec<_>>();
        let list = if rows.is_empty() {
            empty(theme, strings::NO_RESULTS).into_any_element()
        } else {
            v_flex()
                .id("add-project-source-list")
                .max_h(px(312.))
                .overflow_y_scroll()
                .p_2()
                .child(group_label(theme, strings::SOURCES))
                .children(rows)
                .into_any_element()
        };
        v_flex()
            .child(self.input_row(theme, None, cx))
            .child(list)
            .child(hints(theme, Some(strings::SELECT), false))
    }

    fn repository(&self, theme: &Theme, kind: Option<&'static str>, cx: &mut Context<Self>) -> Div {
        let (action, message) = match kind {
            None => (strings::CONTINUE, strings::ENTER_URL_HINT),
            Some(_) => (strings::LOOKUP, strings::ENTER_PATH_HINT),
        };
        let label = if self.busy { strings::WORKING } else { action };
        let ready = self.connected && !self.busy && !self.value(cx).trim().is_empty();
        let submit = self
            .submit(label, ready)
            .on_click(cx.listener(|this, _, window, cx| this.lookup(window, cx)));
        v_flex()
            .child(self.input_row(theme, Some(submit), cx))
            .child(empty(theme, message))
            .child(hints(theme, Some(action), true))
    }

    /// Browsing for the project's folder, or for where to clone.
    fn browse_view(
        &self,
        theme: &Theme,
        picked: Option<&super::Picked>,
        cx: &mut Context<Self>,
    ) -> Div {
        let allowed = picked.is_none() || self.can_clone(cx);
        let creates = self.will_create(cx);
        let label = match (picked.is_some(), self.busy, creates) {
            (true, true, _) => strings::CLONING,
            (true, false, true) => strings::CREATE_AND_CLONE,
            (true, false, false) => strings::CLONE,
            (false, _, true) => strings::CREATE_AND_ADD,
            (false, _, false) => strings::ADD,
        };
        let ready = self.connected && !self.busy && allowed && !self.value(cx).trim().is_empty();
        let submit =
            self.submit(label, ready)
                .on_click(cx.listener(|this, _, _, cx| match this.step {
                    Step::Browse => this.add_folder(cx),
                    _ => this.clone_repository(cx),
                }));
        let summary = picked.map(|picked| {
            let link = if picked.web_url.is_empty() {
                picked.url.clone()
            } else {
                picked.web_url.clone()
            };
            v_flex()
                .px_2()
                .pt_2()
                .child(group_label(theme, strings::REPOSITORY))
                .child(
                    h_flex()
                        .gap_2()
                        .px_2()
                        .py_1p5()
                        .child(
                            Icon::new(if picked.host.is_some() {
                                IconName::FolderGit2
                            } else {
                                IconName::Link
                            })
                            .size(px(16.))
                            .text_color(muted(theme)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().text_sm().child(picked.title.clone()))
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted(theme))
                                        .child(link),
                                ),
                        ),
                )
        });
        let message = if !allowed {
            Some(strings::CLONE_PERMISSION)
        } else if creates && picked.is_none() {
            Some(strings::PRESS_ENTER_CREATE)
        } else {
            None
        };
        let list = v_flex()
            .p_2()
            .child(group_label(
                theme,
                if picked.is_some() {
                    strings::SELECT_WHERE
                } else {
                    strings::DIRECTORIES
                },
            ))
            .child(self.folders(theme, true, cx))
            .children(self.folder_status(theme))
            .children(message.map(|message| empty(theme, message).py_2()));
        let footer_action = self.highlight.map(|_| strings::SELECT);
        v_flex()
            .child(self.input_row(theme, Some(submit), cx))
            .children(summary)
            .child(list)
            .child(hints(theme, footer_action, true))
    }

    fn new_project(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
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
            .gap_2()
            .px_4()
            .pt_3()
            .child(
                Icon::new(IconName::FolderGit2)
                    .size(px(16.))
                    .text_color(muted(theme)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(title))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(muted(theme))
                            .child(line),
                    ),
            );
        let publish = self.publish_target().map(|target| {
            let targets = self.publish_targets();
            let several = targets.len() > 1;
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
                    .flex_wrap()
                    .gap_1()
                    .px_2()
                    .children(targets.iter().map(|it| {
                        let kind = it.host.kind;
                        Button::new(format!("publish-host-{kind}"))
                            .label(it.host.label)
                            .variant(if kind == target.host.kind {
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
            let toggle = item(
                theme,
                "publish",
                IconName::FolderGit2,
                title.into(),
                Some(detail.into()),
                false,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.publish = !this.publish;
                cx.notify();
            }))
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
            );
            v_flex()
                .child(group_label(theme, strings::OPTIONS))
                .child(toggle)
                .children(hosts)
        });
        let existing = item(
            theme,
            "add-existing",
            IconName::FolderPlus,
            strings::ADD_EXISTING.into(),
            Some(strings::ADD_EXISTING_DESCRIPTION.into()),
            false,
        )
        .child(
            Icon::new(IconName::ChevronRight)
                .size(px(16.))
                .text_color(muted(theme)),
        )
        .on_click(cx.listener(|this, _, window, cx| this.show(Step::Sources, window, cx)));
        let label = if self.busy {
            strings::CREATING
        } else {
            strings::CREATE
        };
        let submit = self
            .submit(label, self.can_create(cx))
            .on_click(cx.listener(|this, _, _, cx| this.create(cx)));
        v_flex()
            .child(self.input_row(theme, Some(submit), cx))
            .child(summary)
            .child(v_flex().p_2().children(publish).child(existing))
            .child(hints(theme, Some(strings::CREATE), true))
    }
}

impl Render for AddProjectDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let body = match self.step.clone() {
            Step::Machine => self.machine(&theme, cx),
            Step::Connecting(target) => self.connecting(&theme, &target, cx),
            Step::Folder => self.folder(&theme, cx),
            Step::Sources => self.source_list(&theme, cx),
            Step::Browse => self.browse_view(&theme, None, cx),
            Step::Repository(kind) => self.repository(&theme, kind, cx),
            Step::Destination(picked) => self.browse_view(&theme, Some(&picked), cx),
            Step::New => self.new_project(&theme, cx),
        };
        body.id("add-project")
            .track_focus(&self.focus)
            .w_full()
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
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.tab(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Backspace, window, cx| {
                let palette = !matches!(
                    this.step,
                    Step::Machine | Step::Connecting(_) | Step::Folder
                );
                if palette && this.value(cx).is_empty() {
                    cx.stop_propagation();
                    this.back(window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // Only the list of machines has no field to take the keys.
                if this.step != Step::Machine {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "up" => {
                        this.step_highlight(false, cx);
                    }
                    "down" => {
                        this.step_highlight(true, cx);
                    }
                    "enter" => this.enter(false, window, cx),
                    _ => {}
                }
            }))
    }
}
