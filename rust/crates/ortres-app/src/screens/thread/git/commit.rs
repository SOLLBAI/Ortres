//! "Commit changes": which files go in, and the message (`GitActionsControl.tsx`).

use std::collections::HashSet;
use std::ops::Range;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::TextareaState;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::actions::GitActions;
use super::checkout::Checkout;
use super::rules::{Action, ChangedFile, Local};
use super::strings;
use crate::data::ORCHESTRATION_OPERATE;
use crate::live::commands::{holds, notify_failure};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::input::textarea_state;
use crate::ui::{Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, TextareaField};

const ROW: f32 = 28.0;
const SHOWN_ROWS: usize = 7;

pub struct CommitDialog {
    actions: WeakEntity<GitActions>,
    checkout: Entity<Checkout>,
    excluded: HashSet<String>,
    editing: bool,
    can_branch: bool,
    message: Entity<TextareaState>,
    _checkout: Subscription,
}

impl CommitDialog {
    pub fn new(
        actions: WeakEntity<GitActions>,
        checkout: Entity<Checkout>,
        can_branch: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let message = textarea_state(window, cx, strings::MESSAGE_HINT);
        let kept = checkout.update(cx, |checkout, _| std::mem::take(&mut checkout.kept_message));
        if !kept.is_empty() {
            message.update(cx, |message, cx| message.set_value(kept, window, cx));
        }
        let changed = cx.observe(&checkout, |_, _, cx| cx.notify());
        Self {
            actions,
            checkout,
            excluded: HashSet::new(),
            editing: false,
            can_branch,
            message,
            _checkout: changed,
        }
    }

    pub fn open(
        actions: Entity<GitActions>,
        checkout: Entity<Checkout>,
        can_branch: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let actions = actions.downgrade();
        let body = cx.new(|cx| Self::new(actions, checkout, can_branch, window, cx));
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(strings::COMMIT_TITLE)
                .w(px(560.))
                .child(body.clone())
        });
    }

    fn files<'a>(&self, cx: &'a App) -> &'a [ChangedFile] {
        let local = self.checkout.read(cx).local();
        local.map_or(&[], |local| &local.working_tree.files)
    }

    fn commit(&mut self, feature_branch: bool, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().trim().to_owned();
        let files = (!self.excluded.is_empty()).then(|| {
            let kept = self.files(cx).iter().map(|file| &file.path);
            kept.filter(|path| !self.excluded.contains(*path))
                .cloned()
                .collect()
        });
        window.close_dialog(cx);
        let actions = self.actions.clone();
        let message = (!message.is_empty()).then_some(message);
        let _ = actions.update(cx, |actions, cx| {
            actions.start(Action::Commit, message, files, feature_branch, window, cx);
        });
    }

    fn open_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let config = Live::get(cx).and_then(Live::server_config);
        let editor = config.as_ref().and_then(|config| {
            let editors = config.get("availableEditors")?.as_array()?;
            editors.first()?.as_str()
        });
        let root = self.checkout.read(cx).local();
        let root = root.and_then(|local| local.working_tree.root_path.as_deref());
        let (Some(editor), Some(root)) = (editor, root) else {
            window.push_notification(Notification::error(strings::NO_EDITOR), cx);
            return;
        };
        let file = format!("{}/{path}", root.trim_end_matches(['/', '\\']));
        let (request, handle) = (
            json!({ "cwd": file, "editor": editor }),
            window.window_handle(),
        );
        live::call(
            cx,
            "shell.openInEditor",
            request,
            move |_, answer: Result<Value, _>, cx| {
                if let Err(error) = answer {
                    notify_failure(handle, strings::CANNOT_OPEN, &error, cx);
                }
            },
        );
    }

    fn render_file(
        &self,
        index: usize,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let file = self.files(cx).get(index)?;
        let excluded = self.excluded.contains(&file.path);
        let (path, for_check) = (file.path.clone(), file.path.clone());
        let counts = if excluded {
            div()
                .text_color(theme.colors.muted_foreground)
                .child(strings::EXCLUDED)
        } else {
            counts(file.insertions, file.deletions, theme)
        };
        Some(
            h_flex()
                .h(px(ROW))
                .w_full()
                .gap_2()
                .px_2()
                .when(self.editing, |row| {
                    let label = strings::INCLUDE.replace("{path}", &file.path);
                    row.child(
                        Checkbox::new(("commit-include", index))
                            .accessibility_label(label)
                            .checked(!excluded)
                            .on_click(cx.listener(move |this, _: &bool, _, cx| {
                                if !this.excluded.remove(&for_check) {
                                    this.excluded.insert(for_check.clone());
                                }
                                cx.notify();
                            })),
                    )
                })
                .child(
                    h_flex()
                        .id(("commit-file", index))
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .justify_between()
                        .aria_label(strings::OPEN_IN_EDITOR.replace("{path}", &file.path))
                        .when(holds(cx, ORCHESTRATION_OPERATE), |row| {
                            row.cursor_pointer()
                                .hover(|row| row.text_color(theme.colors.foreground))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_file(&path, window, cx);
                                }))
                        })
                        .child(div().min_w_0().truncate().child(file.path.clone()))
                        .child(counts.flex_shrink_0()),
                )
                .into_any_element(),
        )
    }

    fn render_files(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let files = self.files(cx);
        let count = files.len();
        if count == 0 {
            return div()
                .text_color(theme.colors.muted_foreground)
                .child(strings::NONE)
                .into_any_element();
        }
        let chosen = files.iter().filter(|it| !self.excluded.contains(&it.path));
        let (added, removed) = chosen.fold((0, 0), |(added, removed), file| {
            (added + file.insertions, removed + file.deletions)
        });
        let rows = {
            let theme = theme.clone();
            uniform_list(
                "commit-files",
                count,
                cx.processor(move |this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|index| this.render_file(index, &theme, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .w_full()
            .h(px(ROW * count.min(SHOWN_ROWS) as f32))
        };
        v_flex()
            .gap_1()
            .child(
                div()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.border)
                    .font_family(theme.typography.code_font_family.clone())
                    .text_size(theme.typography.text_2xs)
                    .child(rows),
            )
            .child(h_flex().justify_end().child(counts(added, removed, theme)))
            .into_any_element()
    }

    fn render_files_header(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.files(cx).len();
        let all = self.excluded.is_empty();
        let selected = total.saturating_sub(self.excluded.len());
        let editing = self.editing && total > 0;
        h_flex()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .when(editing, |row| {
                        row.child(
                            Checkbox::new("commit-include-all")
                                .accessibility_label(strings::INCLUDE_ALL)
                                .checked(all)
                                .indeterminate(!all && selected > 0)
                                .on_click(cx.listener(|this, _: &bool, _, cx| {
                                    this.excluded = if this.excluded.is_empty() {
                                        let files = this.files(cx).iter();
                                        files.map(|file| file.path.clone()).collect()
                                    } else {
                                        HashSet::new()
                                    };
                                    cx.notify();
                                })),
                        )
                    })
                    .child(strings::FILES)
                    .when(!all && !self.editing, |row| {
                        let chosen = strings::FILES_CHOSEN
                            .replace("{selected}", &selected.to_string())
                            .replace("{total}", &total.to_string());
                        row.child(
                            div()
                                .text_color(theme.colors.muted_foreground)
                                .child(chosen),
                        )
                    }),
            )
            .when(total > 0, |row| {
                row.child(
                    Button::new("commit-edit-files")
                        .label(if self.editing {
                            strings::DONE
                        } else {
                            strings::EDIT
                        })
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.editing = !this.editing;
                            cx.notify();
                        })),
                )
            })
    }
}

/// `+12 -3` in the colours of a diff.
pub(super) fn counts(added: u64, removed: u64, theme: &Theme) -> Div {
    h_flex()
        .gap_2()
        .font_family(theme.typography.code_font_family.clone())
        .text_size(theme.typography.text_2xs)
        .child(
            div()
                .text_color(theme.diff.addition_foreground)
                .child(format!("+{added}")),
        )
        .child(
            div()
                .text_color(theme.diff.deletion_foreground)
                .child(format!("-{removed}")),
        )
}

impl Render for CommitDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let checkout = self.checkout.read(cx);
        let (cwd, busy) = (checkout.cwd().to_owned(), checkout.is_busy());
        let default = Local::default();
        let local = checkout.local().unwrap_or(&default);
        let branch = local.ref_name.clone();
        let is_default = local.is_default_ref;
        let total = local.working_tree.files.len();
        let none = total <= self.excluded.len();
        let fact = |name: &'static str, value: Div| {
            h_flex()
                .gap_3()
                .child(
                    div()
                        .w(px(56.))
                        .flex_shrink_0()
                        .text_color(muted)
                        .child(name),
                )
                .child(value.flex_1().min_w_0())
        };
        v_flex()
            .gap_4()
            .text_size(theme.typography.interface_size)
            .child(div().text_color(muted).child(strings::COMMIT_DETAIL))
            .child(
                v_flex()
                    .gap_2()
                    .child(fact(strings::FOLDER, div().truncate().child(cwd)))
                    .child(fact(
                        strings::BRANCH,
                        h_flex()
                            .gap_2()
                            .child(
                                div().truncate().child(
                                    branch.unwrap_or_else(|| strings::DETACHED_HEAD.to_owned()),
                                ),
                            )
                            .when(is_default, |row| {
                                row.child(
                                    Badge::new("commit-default", strings::DEFAULT_BRANCH)
                                        .variant(BadgeVariant::Warning)
                                        .size(BadgeSize::Sm),
                                )
                            }),
                    ))
                    .child(self.render_files_header(&theme, cx))
                    .child(self.render_files(&theme, cx)),
            )
            .child(
                v_flex().gap_1().child(strings::MESSAGE).child(
                    TextareaField::new("commit-message", self.message.clone())
                        .height(px(72.))
                        .aria_label(strings::MESSAGE),
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        Button::new("commit-cancel")
                            .label(strings::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("commit-new-branch")
                            .label(strings::COMMIT_ON_NEW_BRANCH)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .disabled(!self.can_branch || none || busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("commit-now")
                            .label(strings::COMMIT)
                            .size(ButtonSize::Sm)
                            .disabled(none || busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.commit(false, window, cx);
                            })),
                    ),
            )
    }
}
