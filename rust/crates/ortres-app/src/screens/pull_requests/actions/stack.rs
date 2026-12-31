//! A pull request that is a layer of a stack on the host: its layers, and merging, arming and
//! rebasing them together (`PullRequestStackMenu.tsx`).

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::*;
use serde::Deserialize;
use serde_json::{Value, json};

use super::strings as copy;
use super::{PullRequestScreen, prefers_auto_merge};
use crate::live;
use crate::screens::pull_requests::detail::model::{
    Detail, Reference, Term, counted, host_label, merge_head_pin, readable_failure,
};
use crate::screens::pull_requests::detail::parts::{icon, state_look};
use crate::ui::{Button, ButtonSize, ButtonVariant, Dialog, ToastType};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Layer {
    pub number: u64,
    pub title: Option<String>,
    pub is_draft: Option<bool>,
    pub head_sha: Option<String>,
    pub head_branch: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Stack {
    pub number: u64,
    pub base: String,
    /// From the one on the base to the top.
    pub layers: Vec<Layer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StackAction {
    Merge,
    AutoMerge,
    Rebase,
}

impl StackAction {
    fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::AutoMerge => "enable-auto-merge",
            Self::Rebase => "update-branch",
        }
    }
}

impl Stack {
    fn position(&self, number: u64) -> usize {
        self.layers
            .iter()
            .position(|layer| layer.number == number)
            .map_or(0, |index| index + 1)
    }

    /// The layers `action` touches from `number`: what is under it, or all of them.
    pub(super) fn touched(&self, number: u64, action: StackAction) -> Vec<&Layer> {
        let end = match action {
            StackAction::Rebase => self.layers.len(),
            StackAction::Merge | StackAction::AutoMerge => self.position(number),
        };
        self.layers[..end]
            .iter()
            .filter(|layer| layer.state != "merged")
            .collect()
    }

    pub(super) fn is_possible(&self, number: u64, action: StackAction) -> bool {
        let touched = self.touched(number, action);
        !touched.is_empty()
            && touched.iter().all(|layer| {
                layer.state == "open"
                    && layer.head_sha.is_some()
                    && (action == StackAction::Rebase || layer.is_draft != Some(true))
            })
            && (action == StackAction::Rebase
                || touched.last().is_some_and(|layer| layer.number == number))
    }

    /// What `pullRequests.runAction` takes for the whole stack.
    pub(super) fn request(
        &self,
        number: u64,
        action: StackAction,
        method: &str,
        shown_head: Option<&str>,
    ) -> Option<(u64, Value)> {
        if !self.is_possible(number, action) {
            return None;
        }
        let touched = self.touched(number, action);
        let target = touched.last()?.number;
        let heads: Vec<Value> = touched
            .iter()
            .map(|layer| json!({ "number": layer.number, "headSha": layer.head_sha }))
            .collect();
        let mut extra = json!({
            "stackNumber": self.number,
            "expectedStackHeads": heads,
            "action": action.name(),
        });
        if action == StackAction::Rebase {
            extra["updateMethod"] = json!("rebase");
        } else {
            extra["mergeMethod"] = json!(method);
        }
        if let Value::Object(pin) = merge_head_pin(action.name(), shown_head) {
            for (key, value) in pin {
                extra[key] = value;
            }
        }
        Some((target, extra))
    }
}

fn requests(count: usize, term: Term) -> String {
    match term {
        Term::PullRequest => counted(count as u64, "pull request", "pull requests"),
        Term::MergeRequest => counted(count as u64, "merge request", "merge requests"),
    }
}

impl PullRequestScreen {
    pub(super) fn stack(&self) -> Option<&Stack> {
        self.actions.stack.value.as_deref()?.as_ref()
    }

    pub(super) fn stack_actions(&self, detail: &Detail) -> bool {
        self.actions.stacks_supported
            && detail.capabilities.stacks
            && detail.capabilities.stack_actions
    }

    pub(in crate::screens::pull_requests) fn load_stack(&mut self, cx: &mut Context<Self>) {
        let supported = self.actions.stacks_supported
            && self
                .detail
                .value
                .as_ref()
                .is_some_and(|detail| detail.capabilities.stacks);
        let Some(reference) = self.reference.as_ref().filter(|_| supported) else {
            return;
        };
        let payload = reference.payload();
        let turn = self.actions.stack.start();
        live::call(
            cx,
            "pullRequests.stack",
            payload,
            move |this, result, cx| {
                let result = result.map(|value| {
                    serde_json::from_value::<Option<Stack>>(value)
                        .ok()
                        .flatten()
                        .filter(|stack| !stack.layers.is_empty())
                });
                if this.actions.stack.finish(turn, result) {
                    cx.notify();
                }
            },
        );
    }

    pub(in crate::screens::pull_requests) fn stack_controls(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        let failed = self.actions.stack.error.is_some();
        let Some(stack) = self.stack() else {
            if failed && self.stack_actions(detail) {
                parts.push(
                    Button::new("pull-request-retry-stack")
                        .label(copy::RETRY_STACK)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Ghost)
                        .on_click(cx.listener(|this, _, _, cx| this.load_stack(cx)))
                        .into_any_element(),
                );
            }
            return parts;
        };
        let number = detail.number;
        let position = stack.position(number);
        let size = stack.layers.len();
        let fill = |text: &str| {
            text.replace("{number}", &stack.number.to_string())
                .replace("{position}", &position.to_string())
                .replace("{size}", &size.to_string())
        };
        let actions = self.stack_actions(detail);
        let methods = !detail.merge_methods().is_empty();
        let auto = actions && detail.capabilities.stack_auto_merge;
        let armed = auto && detail.is_open() && detail.auto_merge_enabled == Some(true);
        // Merging waits for the host's own answer.
        let stale = failed || self.actions.stack.pending;
        let busy = stale || self.actions.stack_pending;
        let merge = actions && methods && detail.can("merge") && !armed;
        let auto_merge = auto && methods && detail.can("enable-auto-merge") && !armed;
        let cancel = armed && detail.can("disable-auto-merge");
        let rebase = actions && detail.viewer_permissions.stack_rebase;
        let count = stack.touched(number, StackAction::Merge).len();
        let can_merge = !busy && stack.is_possible(number, StackAction::Merge);
        let can_rebase = !busy && stack.is_possible(number, StackAction::Rebase);
        let not_ready = stack
            .touched(number, StackAction::Merge)
            .iter()
            .any(|layer| layer.state != "open" || layer.is_draft == Some(true));

        let screen = cx.entity().downgrade();
        let theme = self.theme.clone();
        let menu_stack = stack.clone();
        let reference = self.reference.clone();
        parts.push(
            KitButton::new("pull-request-stack")
                .ghost()
                .xsmall()
                .icon(AssetIcon::Layers)
                .label(format!("{position}/{size}"))
                .tooltip(fill(copy::STACK_HINT))
                .accessibility_label(fill(copy::STACK_LABEL))
                .dropdown_menu(move |menu, _, _| {
                    let choose = |label: String, name: AssetIcon, on: bool, action| {
                        let screen = screen.clone();
                        PopupMenuItem::new(label).icon(name).disabled(!on).on_click(
                            move |_, _, cx| {
                                let _ = screen.update(cx, |this, cx| {
                                    this.actions.stack_confirm = Some(action);
                                    cx.notify();
                                });
                            },
                        )
                    };
                    let title =
                        copy::STACK_TITLE.replace("{number}", &menu_stack.number.to_string());
                    let mut menu = menu.max_w(px(360.)).label(title);
                    if failed {
                        let screen = screen.clone();
                        menu = menu.item(
                            PopupMenuItem::new(copy::RETRY_STACK_REFRESH)
                                .icon(AssetIcon::RefreshCw)
                                .on_click(move |_, _, cx| {
                                    let _ = screen.update(cx, |this, cx| this.load_stack(cx));
                                }),
                        );
                    }
                    for layer in menu_stack.layers.iter().rev() {
                        let look = state_look(&theme, &layer.state, layer.is_draft == Some(true));
                        let title = layer
                            .title
                            .as_deref()
                            .filter(|title| !title.is_empty())
                            .unwrap_or(&layer.head_branch);
                        let path = reference.as_ref().map(|reference| {
                            Reference {
                                number: layer.number,
                                ..reference.clone()
                            }
                            .route()
                        });
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "{title} · #{} · {}",
                                layer.number, look.label
                            ))
                            .icon(icon(look.icon, 14., look.color))
                            .checked(layer.number == number)
                            .on_click(move |_, _, cx| {
                                if let Some(path) = &path {
                                    crate::shell::navigate(path.clone(), cx);
                                }
                            }),
                        );
                    }
                    menu = menu.label(format!("↳ {}", menu_stack.base));
                    if merge || auto_merge || cancel || rebase {
                        menu = menu.separator();
                    }
                    if merge {
                        let label = format!("{} ({count})", copy::MERGE_STACK);
                        menu = menu.item(choose(
                            label,
                            AssetIcon::GitMerge,
                            can_merge,
                            StackAction::Merge,
                        ));
                    }
                    if auto_merge {
                        let label = format!("{} ({count})", copy::AUTO_MERGE_STACK);
                        menu = menu.item(choose(
                            label,
                            AssetIcon::Clock,
                            can_merge,
                            StackAction::AutoMerge,
                        ));
                    }
                    if cancel {
                        let screen = screen.clone();
                        menu = menu.item(
                            PopupMenuItem::new(copy::CANCEL_STACK_AUTO_MERGE)
                                .icon(AssetIcon::X)
                                .disabled(busy)
                                .on_click(move |_, _, cx| {
                                    let _ = screen
                                        .update(cx, |this, cx| this.cancel_stack_auto_merge(cx));
                                }),
                        );
                    }
                    if rebase {
                        menu = menu.item(choose(
                            copy::REBASE_STACK.to_owned(),
                            AssetIcon::RefreshCw,
                            can_rebase,
                            StackAction::Rebase,
                        ));
                    }
                    if not_ready && (merge || auto_merge) {
                        menu = menu.label(copy::STACK_NOT_READY);
                    }
                    menu
                })
                .into_any_element(),
        );

        let leads_with_auto = auto_merge && prefers_auto_merge(self.checks_state());
        if (leads_with_auto || merge) && detail.is_open() {
            let action = if leads_with_auto {
                StackAction::AutoMerge
            } else {
                StackAction::Merge
            };
            let hint = if stale {
                copy::CHECKING_STACK_HOST.to_owned()
            } else {
                copy::MERGE_THROUGH
                    .replace("{number}", &number.to_string())
                    .replace("{base}", &stack.base)
                    .replace("{requests}", &requests(count, detail.term()))
            };
            parts.push(
                Button::new("pull-request-merge-stack")
                    .label(if leads_with_auto {
                        copy::AUTO_MERGE_STACK
                    } else {
                        copy::MERGE_STACK
                    })
                    .icon(if leads_with_auto {
                        AssetIcon::Clock
                    } else {
                        AssetIcon::GitMerge
                    })
                    .size(ButtonSize::Xs)
                    .disabled(!can_merge)
                    .tooltip(hint)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.actions.stack_confirm = Some(action);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        parts
    }

    pub(super) fn stack_dialog(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let action = self.actions.stack_confirm?;
        let stack = self.stack()?;
        let touched = stack.touched(detail.number, action);
        let (title, text, confirm) = match action {
            StackAction::Merge => (
                copy::MERGE_STACK_TITLE,
                copy::MERGE_STACK_TEXT,
                copy::MERGE_STACK,
            ),
            StackAction::AutoMerge => (
                copy::AUTO_MERGE_STACK_TITLE,
                copy::AUTO_MERGE_STACK_TEXT,
                copy::ENABLE_AUTO_MERGE,
            ),
            StackAction::Rebase => (
                copy::REBASE_STACK_TITLE,
                copy::REBASE_STACK_TEXT,
                copy::REBASE_STACK,
            ),
        };
        let text = text
            .replace("{number}", &detail.number.to_string())
            .replace("{base}", &stack.base)
            .replace("{method}", &self.merge_method(detail))
            .replace("{host}", host_label(&detail.provider).unwrap_or("host"));
        let muted = self.theme.colors.muted_foreground;
        let layers = touched.iter().map(|layer| {
            let look = state_look(&self.theme, &layer.state, layer.is_draft == Some(true));
            let name = layer.title.as_ref().unwrap_or(&layer.head_branch).clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .rounded(self.theme.sizes.radius_md)
                .bg(self.theme.colors.muted.opacity(0.5))
                .child(icon(look.icon, 14., look.color))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("#{} · {}", layer.number, look.label)),
                )
        });
        let list = div()
            .id("pull-request-stack-layers")
            .max_h(px(192.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .px_6()
            .pb_4()
            .text_sm()
            .children(layers);
        let screen = cx.entity().downgrade();
        Some(
            Dialog::new("pull-request-stack-dialog")
                .open(true)
                .title(title.replace("{requests}", &requests(touched.len(), detail.term())))
                .description(text)
                .child(list)
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("pull-request-stack-cancel")
                                .label(copy::CANCEL)
                                .size(ButtonSize::Sm)
                                .variant(ButtonVariant::Outline)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.actions.stack_confirm = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("pull-request-stack-confirm")
                                .label(confirm)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.run_stack_action(action, cx);
                                })),
                        ),
                )
                .on_open_change(move |open, _, cx| {
                    if !open {
                        let _ = screen.update(cx, |this, cx| {
                            this.actions.stack_confirm = None;
                            cx.notify();
                        });
                    }
                })
                .into_any_element(),
        )
    }

    fn run_stack_action(&mut self, action: StackAction, cx: &mut Context<Self>) {
        self.actions.stack_confirm = None;
        cx.notify();
        let (Some(detail), Some(reference), Some(stack)) =
            (&self.detail.value, &self.reference, self.stack())
        else {
            return;
        };
        let stale = self.actions.stack.pending || self.actions.stack.error.is_some();
        let request = stack.request(
            detail.number,
            action,
            &self.merge_method(detail),
            self.shown_head.as_deref(),
        );
        let Some((target, extra)) = request.filter(|_| !stale && !self.actions.stack_pending)
        else {
            return;
        };
        let mut payload = reference.with(extra);
        payload["number"] = json!(target);
        let (number, host) = (
            detail.number,
            host_label(&detail.provider).unwrap_or("host"),
        );
        let working = match action {
            StackAction::Merge => copy::MERGING_STACK,
            StackAction::AutoMerge => copy::ENABLING_STACK,
            StackAction::Rebase => copy::REBASING_STACK,
        };
        self.actions.stack_pending = true;
        let toast = self.toast(ToastType::Loading, working, None, cx);
        live::call(
            cx,
            "pullRequests.runAction",
            payload,
            move |this, result, cx| {
                this.actions.stack_pending = false;
                this.dismiss_toast(&toast);
                match result {
                    Ok(_) => {
                        let (title, text) = match action {
                            StackAction::Merge => {
                                (copy::STACK_MERGED, Some(copy::STACK_MERGED_TEXT))
                            }
                            StackAction::AutoMerge => {
                                (copy::STACK_ENABLED, Some(copy::STACK_ENABLED_TEXT))
                            }
                            StackAction::Rebase => (copy::STACK_REBASED, None),
                        };
                        let text = text.map(|text| {
                            text.replace("{host}", host)
                                .replace("{number}", &number.to_string())
                        });
                        this.toast(ToastType::Success, title, text, cx);
                    }
                    Err(error) => {
                        let (title, hint) = match action {
                            StackAction::Merge => (
                                copy::STACK_NOT_MERGED,
                                copy::action_failure("merge", "", false).1,
                            ),
                            StackAction::AutoMerge => (
                                copy::STACK_NOT_ENABLED,
                                copy::action_failure("merge", "", false).1,
                            ),
                            StackAction::Rebase => (
                                copy::STACK_NOT_REBASED,
                                copy::STACK_REBASE_REFUSED.to_owned(),
                            ),
                        };
                        let reason = readable_failure(&error, &hint);
                        this.toast(ToastType::Error, title, Some(reason), cx);
                    }
                }
                this.load(cx);
            },
        );
    }

    fn cancel_stack_auto_merge(&mut self, cx: &mut Context<Self>) {
        let (Some(reference), Some(stack)) = (&self.reference, self.stack()) else {
            return;
        };
        if self.actions.stack_pending {
            return;
        }
        let payload = reference.with(json!({
            "stackNumber": stack.number,
            "action": "disable-auto-merge",
        }));
        self.actions.stack_pending = true;
        live::call(cx, "pullRequests.runAction", payload, |this, result, cx| {
            this.actions.stack_pending = false;
            if let Err(error) = result {
                let reason = readable_failure(&error, copy::STACK_CANCEL_REFUSED);
                this.toast(
                    ToastType::Error,
                    copy::STACK_NOT_CANCELLED,
                    Some(reason),
                    cx,
                );
            }
            this.load(cx);
        });
        cx.notify();
    }
}
