//! The checks of a pull request and what can be done with it: merge, auto-merge, close,
//! reopen, revert, delete the branch, and the same for a stack.

mod checks;
mod stack;
pub mod strings;

use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::*;
use ortres_client::pull_request_editing::{
    MaintainerEditsChoice, maintainer_edits_choice_in_force,
};
use serde_json::{Value, json};

use super::detail::model::{
    ChecksState, Detail, Primary, host_label, merge_head_pin, readable_failure,
    resolve_merge_method,
};
use super::detail::parts::{hinted, icon};
use super::detail::strings as detail_copy;
use super::detail::{Loaded, PullRequestScreen};
use crate::live;
use crate::shell::Shell;
use crate::ui::{AlertDialog, Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ToastType};
use stack::{Stack, StackAction};
use strings as copy;

pub use checks::summarize_checks;

pub const SCREEN_ID: &str = "P5";
pub const IMPLEMENTED: bool = true;

/// The checks and the actions are in the header of the pull request.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    super::detail::render(shell, window, cx)
}

const CONFIRM_WINDOW: Duration = Duration::from_secs(3);

struct Armed {
    action: &'static str,
    focus: FocusHandle,
    _expires: Task<()>,
}

#[derive(Default)]
pub struct Actions {
    pub(super) stacks_supported: bool,
    pub(super) checks_supported: bool,
    pub(super) default_method: Option<String>,
    /// What the reader chose here, or how the host will merge it on its own.
    method: Option<String>,
    pub(super) pending: Option<&'static str>,
    /// The action that a second press runs.
    armed: Option<Armed>,
    deleting_branch: bool,
    stack: Loaded<Option<Stack>>,
    stack_confirm: Option<StackAction>,
    stack_pending: bool,
    maintainer: Option<MaintainerEditsChoice>,
    maintainer_saving: bool,
}

impl Actions {
    /// Takes over what a newer answer of the host says.
    pub(super) fn settle(&mut self, detail: &Detail) {
        if detail.auto_merge_method.is_some() {
            self.method.clone_from(&detail.auto_merge_method);
        }
        self.maintainer = maintainer_edits_choice_in_force(
            self.maintainer.as_ref(),
            &detail.url,
            detail.observed_at,
            self.maintainer_saving,
        );
    }
}

/// Which rows the menu offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Offers {
    pub draft_toggle: bool,
    pub merge_now: bool,
    pub enable_auto_merge: bool,
    pub disable_auto_merge: bool,
    pub merge_methods: bool,
    pub delete_branch: bool,
}

/// `single` is false while the pull request is part of a stack, or may be.
pub(super) fn offers(detail: &Detail, primary: Option<Primary>, single: bool) -> Offers {
    let open = detail.is_open();
    let armed = open && detail.auto_merge_enabled == Some(true);
    let methods = detail.merge_methods().len();
    let mergeable = open
        && !detail.is_draft
        && !detail.conflicting()
        && detail.mergeability != "waiting-for-approval"
        && methods > 0;
    let auto_primary = matches!(
        primary,
        Some(Primary::EnableAutoMerge | Primary::AutoMergeArmed)
    );
    let immediate_mergeable = single && detail.unresolved_threads_block_merge != Some(true);
    Offers {
        draft_toggle: open
            && detail.can(if detail.is_draft { "ready" } else { "draft" })
            && !(detail.is_draft && primary == Some(Primary::Ready)),
        merge_now: immediate_mergeable && mergeable && auto_primary && detail.can("merge"),
        enable_auto_merge: single
            && mergeable
            && !armed
            && primary != Some(Primary::EnableAutoMerge)
            && detail.can("enable-auto-merge"),
        disable_auto_merge: armed && detail.can("disable-auto-merge"),
        merge_methods: immediate_mergeable && mergeable && methods > 1 && detail.can("merge"),
        delete_branch: detail.can_delete_branch(),
    }
}

impl PullRequestScreen {
    fn is_armed(&self, action: &str) -> bool {
        self.actions
            .armed
            .as_ref()
            .is_some_and(|armed| armed.action == action)
    }

    /// The first press asks, a second one within three seconds runs `action`.
    pub(super) fn confirm_or(
        &mut self,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.is_armed(action) {
            self.actions.armed = None;
            cx.notify();
            return true;
        }
        let expires = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONFIRM_WINDOW).await;
            let _ = this.update(cx, |this, cx| {
                this.actions.armed = None;
                cx.notify();
            });
        });
        let focus = cx.focus_handle();
        let handle = focus.clone();
        // After the menu it was chosen from gave the focus back.
        if matches!(action, "close" | "revert" | "merge" | "enable-auto-merge") {
            window.defer(cx, move |window, cx| handle.focus(window, cx));
        }
        self.actions.armed = Some(Armed {
            action,
            focus,
            _expires: expires,
        });
        cx.notify();
        false
    }

    pub(super) fn is_confirming(&self, action: &str) -> bool {
        self.is_armed(action)
    }

    fn two_step(&mut self, action: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.actions.pending.is_none() && self.confirm_or(action, window, cx) {
            let extra = self.merge_extra(action);
            self.perform(action, extra, cx);
        }
    }

    fn merge_extra(&self, action: &str) -> Value {
        match &self.detail.value {
            Some(detail) if matches!(action, "merge" | "enable-auto-merge") => {
                json!({ "mergeMethod": self.merge_method(detail) })
            }
            _ => json!({}),
        }
    }

    pub(super) fn merge_method(&self, detail: &Detail) -> String {
        resolve_merge_method(
            &detail.merge_methods(),
            self.actions.method.as_deref(),
            self.actions.default_method.as_deref(),
            None,
        )
    }

    pub(super) fn perform(&mut self, action: &'static str, extra: Value, cx: &mut Context<Self>) {
        if self.actions.pending.is_some() {
            return;
        }
        self.actions.pending = Some(action);
        self.finish_action(action, extra, cx);
        cx.notify();
    }

    /// Sends `action`, which [`Self::perform`] or the composer already marked as pending.
    pub(super) fn finish_action(
        &mut self,
        action: &'static str,
        extra: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(reference) = &self.reference else {
            self.actions.pending = None;
            return;
        };
        let rebase = extra.get("updateMethod").and_then(Value::as_str) == Some("rebase");
        let mut payload = reference.with(extra);
        payload["action"] = json!(action);
        if let Value::Object(pin) = merge_head_pin(action, self.shown_head.as_deref()) {
            for (key, value) in pin {
                payload[key] = value;
            }
        }
        live::call(
            cx,
            "pullRequests.runAction",
            payload,
            move |this, result, cx| {
                this.actions.pending = None;
                let term = this.term().lower();
                if let Err(error) = result {
                    let (title, hint) = copy::action_failure(action, term, rebase);
                    let reason = readable_failure(&error, &hint);
                    this.toast(ToastType::Error, title, Some(reason), cx);
                    // A refused merge usually means new commits.
                    if matches!(action, "merge" | "enable-auto-merge") {
                        this.load(cx);
                    }
                    cx.notify();
                    return;
                }
                match action {
                    "revert" => {
                        let title = copy::REVERT_OPENED.replace("{term}", term);
                        this.toast(ToastType::Success, title, None, cx);
                    }
                    "delete-branch" => {
                        this.toast(ToastType::Success, copy::BRANCH_DELETED, None, cx);
                    }
                    _ => {}
                }
                if matches!(action, "update-branch" | "approve-workflows") {
                    // The reader asked for the commits this makes.
                    this.refresh_from_host(action == "update-branch", cx);
                } else {
                    this.load(cx);
                }
            },
        );
    }

    fn owned_by_stack(&self, detail: &Detail) -> bool {
        self.stack_actions(detail) && self.stack().is_some()
    }

    /// Why this one cannot be merged on its own right now.
    fn stack_blocked(&self, detail: &Detail) -> Option<&'static str> {
        if !self.stack_actions(detail) {
            return None;
        }
        if self.actions.stack.error.is_some() {
            Some(copy::STACK_UNKNOWN)
        } else if self.actions.stack.value.is_none() {
            Some(copy::CHECKING_STACK)
        } else {
            None
        }
    }

    /// Why an immediate merge is blocked; auto-merge may still be armed.
    fn merge_blocked(&self, detail: &Detail) -> Option<&'static str> {
        if detail.unresolved_threads_block_merge == Some(true) {
            Some(copy::RESOLVE_THREADS)
        } else {
            self.stack_blocked(detail)
        }
    }

    fn primary(&self, detail: &Detail) -> Option<Primary> {
        detail.primary(self.checks_state(), !self.owned_by_stack(detail))
    }

    pub(super) fn primary_action(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        let primary = self.primary(detail);
        let armed_label = copy::auto_merge(detail.auto_merge_method.as_deref());
        let armed = detail.is_open() && detail.auto_merge_enabled == Some(true);
        if armed {
            parts.push(
                hinted(
                    "pull-request-auto-merge",
                    copy::AUTO_MERGE_HINT.replace("{label}", armed_label),
                    Badge::new("pull-request-auto-merge-badge", armed_label)
                        .variant(BadgeVariant::Info)
                        .size(BadgeSize::Control),
                )
                .into_any_element(),
            );
        }
        let colors = &self.theme.colors;
        match primary {
            Some(Primary::Resolve) => {
                let hint = copy::CONFLICTS_WITH.replace("{base}", &detail.base_branch);
                parts.push(
                    hinted(
                        "pull-request-conflicts",
                        hint.clone(),
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_sm()
                            .text_color(colors.warning_foreground)
                            .child(icon(
                                AssetIcon::TriangleAlert,
                                14.,
                                colors.warning_foreground,
                            ))
                            .child(hint),
                    )
                    .into_any_element(),
                );
            }
            Some(Primary::Ready) => parts.push(
                Button::new("pull-request-ready")
                    .label(copy::READY)
                    .icon(AssetIcon::GitPullRequestArrow)
                    .size(ButtonSize::Sm)
                    .disabled(self.actions.pending.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.perform("ready", json!({}), cx)))
                    .into_any_element(),
            ),
            Some(Primary::Merge) => {
                if let Some(reason) = self.merge_blocked(detail) {
                    parts.push(
                        hinted(
                            "pull-request-merge-blocked",
                            reason.to_owned(),
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_sm()
                                .text_color(colors.warning_foreground)
                                .child(icon(
                                    AssetIcon::TriangleAlert,
                                    14.,
                                    colors.warning_foreground,
                                ))
                                .child(reason),
                        )
                        .into_any_element(),
                    );
                }
                let label = copy::merge_method(&self.merge_method(detail));
                parts.push(self.merge_button(detail, "merge", label, cx));
                parts.extend(self.merge_choice(detail, cx));
            }
            Some(Primary::EnableAutoMerge) => {
                let label = copy::auto_merge(Some(&self.merge_method(detail)));
                parts.push(self.merge_button(detail, "enable-auto-merge", label, cx));
                parts.extend(self.merge_choice(detail, cx));
            }
            // The state beside the number says it.
            Some(Primary::Merged | Primary::Closed | Primary::AutoMergeArmed) | None => {}
        }
        parts.extend(self.menu_confirmation(primary, cx));
        parts
    }

    fn merge_button(
        &self,
        detail: &Detail,
        action: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocked = if action == "merge" {
            self.merge_blocked(detail)
        } else {
            self.stack_blocked(detail)
        };
        let shown = if self.actions.pending == Some(action) {
            pending_label(action)
        } else if self.is_armed(action) {
            confirm_label(action)
        } else {
            label
        };
        let mut button = Button::new(format!("pull-request-{action}"))
            .label(shown)
            .icon(if self.is_armed(action) {
                AssetIcon::Check
            } else {
                AssetIcon::GitMerge
            })
            .size(ButtonSize::Sm)
            .disabled(self.actions.pending.is_some() || blocked.is_some())
            .on_click(cx.listener(move |this, _, window, cx| this.two_step(action, window, cx)));
        if let Some(reason) = blocked {
            button = button.tooltip(reason);
        }
        button.into_any_element()
    }

    /// The other ways to merge, beside the button that merges.
    fn merge_choice(&self, detail: &Detail, cx: &mut Context<Self>) -> Option<AnyElement> {
        let methods: Vec<_> = detail
            .merge_methods()
            .into_iter()
            .map(str::to_owned)
            .collect();
        if methods.len() < 2 {
            return None;
        }
        let current = self.merge_method(detail);
        let screen = cx.entity().downgrade();
        Some(
            KitButton::new("pull-request-merge-method")
                .outline()
                .small()
                .border_color(self.theme.colors.input)
                .icon(AssetIcon::ChevronDown)
                .disabled(self.actions.pending.is_some())
                .tooltip(copy::MERGE_METHOD)
                .accessibility_label(copy::MERGE_METHOD)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    for method in &methods {
                        let (screen, chosen) = (screen.clone(), method.clone());
                        menu = menu.item(
                            PopupMenuItem::new(copy::merge_method(method))
                                .checked(*method == current)
                                .on_click(move |_, _, cx| {
                                    let _ = screen.update(cx, |this, cx| {
                                        this.actions.method = Some(chosen.clone());
                                        cx.notify();
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    /// What was chosen in the menu and still waits for its second press.
    fn menu_confirmation(
        &self,
        primary: Option<Primary>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(action @ ("close" | "revert" | "merge")) = self.actions.pending
            && !(action == "merge" && primary == Some(Primary::Merge))
        {
            return (action == "merge").then(|| copy::MERGING.into_any_element());
        }
        let armed = self.actions.armed.as_ref()?;
        let action = armed.action;
        let shown_elsewhere = match action {
            "merge" => primary == Some(Primary::Merge),
            "enable-auto-merge" => primary == Some(Primary::EnableAutoMerge),
            "close" | "revert" => false,
            _ => true,
        };
        if shown_elsewhere {
            return None;
        }
        let button = KitButton::new("pull-request-confirm")
            .label(confirm_label(action))
            .icon(AssetIcon::Check)
            .small()
            .track_focus(&armed.focus)
            .on_click(cx.listener(move |this, _, window, cx| this.two_step(action, window, cx)));
        let button = if action == "close" {
            button.danger().outline()
        } else {
            button.primary()
        };
        Some(
            div()
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if event.keystroke.key == "escape" {
                        this.actions.armed = None;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
                .child(button)
                .into_any_element(),
        )
    }

    pub(super) fn actions_menu(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let refreshing = self.invalidating || (self.detail.pending && self.detail.value.is_some());
        let term = detail.term();
        let hint = if refreshing {
            copy::REFRESHING.replace("{term}", term.lower())
        } else {
            copy::MORE_ACTIONS.replace("{term}", term.lower())
        };
        let view = MenuView {
            refreshing,
            busy: self.actions.pending.is_some(),
            offers: offers(
                detail,
                self.primary(detail),
                self.stack_blocked(detail).is_none() && !self.owned_by_stack(detail),
            ),
            method: self.merge_method(detail),
            methods: detail
                .merge_methods()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            maintainer_edits: detail.can_edit_maintainer_edits().then(|| {
                self.actions
                    .maintainer
                    .as_ref()
                    .map_or(detail.maintainer_can_modify == Some(true), |it| it.value)
            }),
            maintainer_saving: self.actions.maintainer_saving,
            guide: (self.guide.enabled && self.guide.can_write).then(|| {
                if self.guide.is_running() {
                    copy::WRITING_GUIDE
                } else if self.guide.is_written() {
                    copy::REWRITE_GUIDE
                } else {
                    copy::WRITE_GUIDE
                }
            }),
            guide_running: self.guide.is_running(),
            is_draft: detail.is_draft,
            state: detail.state.clone(),
            can_change_state: match detail.state.as_str() {
                "open" => detail.can("close"),
                "closed" => detail.can("reopen"),
                _ => detail.can("revert"),
            },
            branch: detail.head_branch.clone(),
            connected: self.connected,
            url: detail.url.clone(),
            number: detail.number,
            term_lower: term.lower(),
            term_short: term.short(),
            host: host_label(&detail.provider).map_or_else(
                || detail_copy::OPEN_ON_HOST.to_owned(),
                |host| detail_copy::OPEN_ON.replace("{host}", host),
            ),
        };
        let screen = cx.entity().downgrade();
        KitButton::new("pull-request-actions")
            .ghost()
            .small()
            .icon(AssetIcon::Ellipsis)
            .loading(refreshing)
            .tooltip(hint.clone())
            .accessibility_label(hint)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                view.build(menu, &screen)
            })
    }

    fn save_maintainer_edits(&mut self, value: bool, cx: &mut Context<Self>) {
        let (Some(detail), Some(reference)) = (&self.detail.value, &self.reference) else {
            return;
        };
        if self.actions.maintainer_saving {
            return;
        }
        let previous = self.actions.maintainer.clone();
        self.actions.maintainer = Some(MaintainerEditsChoice {
            key: detail.url.clone(),
            observed_at: detail.observed_at,
            value,
        });
        self.actions.maintainer_saving = true;
        let payload = reference.with(json!({ "maintainerCanModify": value }));
        live::call(
            cx,
            "pullRequests.update",
            payload,
            move |this, result, cx| {
                this.actions.maintainer_saving = false;
                match result {
                    Ok(_) => this.load(cx),
                    Err(error) => {
                        this.actions.maintainer = previous;
                        let reason = readable_failure(&error, copy::TRY_AGAIN);
                        let title = copy::MAINTAINER_EDITS_NOT_SAVED;
                        this.toast(ToastType::Error, title, Some(reason), cx);
                    }
                }
            },
        );
        cx.notify();
    }

    pub(super) fn action_dialogs(
        &self,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut dialogs = Vec::new();
        dialogs.extend(self.stack_dialog(detail, cx));
        if self.actions.deleting_branch {
            let screen = cx.entity().downgrade();
            let confirm = screen.clone();
            let repository = detail
                .head_repository_name_with_owner
                .as_ref()
                .unwrap_or(&detail.repository);
            dialogs.push(
                AlertDialog::new("pull-request-delete-branch")
                    .open(true)
                    .title(copy::DELETE_BRANCH_TITLE.replace("{branch}", &detail.head_branch))
                    .description(
                        copy::DELETE_BRANCH_HINT
                            .replace("{branch}", &detail.head_branch)
                            .replace("{repository}", repository),
                    )
                    .cancel_label(copy::CANCEL)
                    .confirm_label(copy::DELETE_BRANCH)
                    .destructive(true)
                    .on_open_change(move |open, _, cx| {
                        let _ = screen.update(cx, |this, cx| {
                            this.actions.deleting_branch = open;
                            cx.notify();
                        });
                    })
                    .on_confirm(move |_, _, cx| {
                        let _ = confirm.update(cx, |this, cx| {
                            this.actions.deleting_branch = false;
                            this.perform("delete-branch", json!({}), cx);
                        });
                    })
                    .into_any_element(),
            );
        }
        dialogs
    }
}

fn pending_label(action: &str) -> &'static str {
    match action {
        "merge" => copy::MERGING,
        "enable-auto-merge" => copy::ENABLING,
        _ => copy::APPROVING,
    }
}

fn confirm_label(action: &str) -> &'static str {
    match action {
        "merge" => copy::CONFIRM_MERGE,
        "enable-auto-merge" => copy::CONFIRM_AUTO_MERGE,
        "close" => copy::CONFIRM_CLOSE,
        "revert" => copy::CONFIRM_REVERT,
        _ => copy::CONFIRM_APPROVE,
    }
}

/// What the menu shows, taken when the header is drawn.
struct MenuView {
    refreshing: bool,
    busy: bool,
    offers: Offers,
    method: String,
    methods: Vec<String>,
    /// The switch as it stands, where the viewer may change it.
    maintainer_edits: Option<bool>,
    maintainer_saving: bool,
    guide: Option<&'static str>,
    guide_running: bool,
    is_draft: bool,
    state: String,
    can_change_state: bool,
    branch: String,
    connected: bool,
    url: String,
    number: u64,
    term_lower: &'static str,
    term_short: &'static str,
    host: String,
}

impl MenuView {
    fn build(&self, menu: PopupMenu, screen: &WeakEntity<PullRequestScreen>) -> PopupMenu {
        let item = |label: String,
                    name: AssetIcon,
                    disabled: bool,
                    run: Box<
            dyn Fn(&mut PullRequestScreen, &mut Window, &mut Context<PullRequestScreen>),
        >| {
            let screen = screen.clone();
            PopupMenuItem::new(label)
                .icon(name)
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    let _ = screen.update(cx, |this, cx| run(this, window, cx));
                })
        };
        let act = |label: &str, name: AssetIcon, action: &'static str| {
            item(
                label.to_owned(),
                name,
                self.busy,
                Box::new(move |this, _, cx| this.perform(action, json!({}), cx)),
            )
        };
        let ask = |label: String, name: AssetIcon, action: &'static str| {
            item(
                label,
                name,
                self.busy,
                Box::new(move |this, window, cx| this.two_step(action, window, cx)),
            )
        };
        let mut menu = menu.max_w(px(340.)).item(item(
            copy::REFRESH.to_owned(),
            AssetIcon::RefreshCw,
            self.refreshing || !self.connected,
            Box::new(|this, _, cx| this.refresh_from_host(false, cx)),
        ));
        menu = menu
            .item(item(
                copy::ASK_A_QUESTION.to_owned(),
                AssetIcon::MessageCircleQuestionMark,
                false,
                Box::new(|this, window, cx| this.ask_in_a_thread(false, window, cx)),
            ))
            .item(item(
                copy::EXPLAIN_THIS.replace("{term}", self.term_short),
                AssetIcon::BookOpen,
                false,
                Box::new(|this, window, cx| this.ask_in_a_thread(true, window, cx)),
            ));
        if let Some(label) = self.guide {
            menu = menu.item(item(
                label.to_owned(),
                AssetIcon::ScrollText,
                self.guide_running || !self.connected,
                Box::new(|this, _, cx| this.write_guide(cx)),
            ));
        }
        menu = menu.separator();
        if let Some(value) = self.maintainer_edits {
            menu = menu
                .item(
                    item(
                        copy::MAINTAINER_EDITS.to_owned(),
                        AssetIcon::Users,
                        self.maintainer_saving || !self.connected,
                        Box::new(move |this, _, cx| this.save_maintainer_edits(!value, cx)),
                    )
                    .checked(value),
                )
                .label(copy::MAINTAINER_EDITS_HINT)
                .separator();
        }
        let offers = self.offers;
        if offers.draft_toggle {
            menu = menu.item(if self.is_draft {
                act(copy::READY, AssetIcon::GitPullRequestArrow, "ready")
            } else {
                act(copy::TO_DRAFT, AssetIcon::GitPullRequestDraft, "draft")
            });
        }
        if offers.merge_now {
            menu = menu.item(ask(
                copy::MERGE_NOW.to_owned(),
                AssetIcon::GitMerge,
                "merge",
            ));
        }
        if offers.disable_auto_merge {
            menu = menu.item(act(
                copy::DISABLE_AUTO_MERGE,
                AssetIcon::GitMerge,
                "disable-auto-merge",
            ));
        } else if offers.enable_auto_merge {
            menu = menu.item(ask(
                copy::ENABLE_AUTO_MERGE.to_owned(),
                AssetIcon::GitMerge,
                "enable-auto-merge",
            ));
        }
        if offers.merge_methods {
            menu = menu.separator();
            for method in &self.methods {
                let chosen = method.clone();
                menu = menu.item(
                    item(
                        copy::merge_method(method).to_owned(),
                        AssetIcon::GitMerge,
                        self.busy,
                        Box::new(move |this, _, cx| {
                            this.actions.method = Some(chosen.clone());
                            cx.notify();
                        }),
                    )
                    .checked(*method == self.method),
                );
            }
        }
        let (url, link, number) = (self.url.clone(), self.url.clone(), self.number);
        menu = menu
            .separator()
            .item(item(
                self.host.clone(),
                AssetIcon::ExternalLink,
                false,
                Box::new(move |_, _, cx| cx.open_url(&url)),
            ))
            .item(item(
                copy::COPY_LINK.to_owned(),
                AssetIcon::Link,
                false,
                Box::new(move |this, _, cx| this.copy(link.clone(), cx)),
            ))
            .item(item(
                copy::COPY_NUMBER.replace("{term}", self.term_short),
                AssetIcon::Copy,
                false,
                Box::new(move |this, _, cx| this.copy(number.to_string(), cx)),
            ));
        if self.can_change_state {
            menu = menu.separator().item(match self.state.as_str() {
                "open" => ask(
                    copy::CLOSE.replace("{term}", self.term_lower),
                    AssetIcon::GitPullRequestClosed,
                    "close",
                )
                .danger(),
                "closed" => act(
                    &copy::REOPEN.replace("{term}", self.term_lower),
                    AssetIcon::GitPullRequestArrow,
                    "reopen",
                ),
                _ => ask(copy::REVERT.to_owned(), AssetIcon::RotateCcw, "revert"),
            });
        }
        if offers.delete_branch {
            menu = menu.separator().item(
                item(
                    format!("{} {}", copy::DELETE_BRANCH, self.branch),
                    AssetIcon::Trash,
                    self.busy || !self.connected,
                    Box::new(|this, _, cx| {
                        this.actions.deleting_branch = true;
                        cx.notify();
                    }),
                )
                .danger(),
            );
        }
        menu
    }
}

/// Whether arming auto-merge should lead, because checks have not passed.
fn prefers_auto_merge(checks: Option<ChecksState>) -> bool {
    checks.is_some_and(|state| state != ChecksState::Passing)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
