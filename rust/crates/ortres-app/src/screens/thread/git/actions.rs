//! The Git button of a checkout: its next step, the menu with the others, and what runs now
//! (`GitActionsControl.tsx`).

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::checkout::{Checkout, OnBranch, Request};
use super::commit::CommitDialog;
use super::place::Place;
use super::publish::PublishDialog;
use super::rules::{self, Action, Quick, Status};
use super::strings;
use crate::data::{ORCHESTRATION_OPERATE, SOURCE_CONTROL_WRITE};
use crate::live::commands::{dispatch, holds, now_ms};
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::details::row;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, Spinner, SpinnerSize, Tooltip};

/// Where the button stands: in the header, or as a row of the details panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Header,
    Row,
}

pub struct GitActions {
    context: Entity<ThreadContext>,
    checkout: Option<Entity<Checkout>>,
    look: Look,
    /// Recorded data has no connection to ask for permissions.
    recorded: bool,
    _checkout: Option<Subscription>,
    _context: Subscription,
    _clock: Option<Task<()>>,
}

impl GitActions {
    pub fn new(context: Entity<ThreadContext>, look: Look, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            checkout: None,
            look,
            recorded: false,
            _checkout: None,
            _context: changed,
            _clock: None,
        };
        this.follow(cx);
        this
    }

    pub fn recorded(
        context: Entity<ThreadContext>,
        checkout: Entity<Checkout>,
        look: Look,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(context, look, cx);
        this.checkout = Some(checkout);
        this.recorded = true;
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.recorded {
            return;
        }
        let place = Place::read(self.context.read(cx), cx);
        let cwd = place.cwd().filter(|_| !place.is_scratch());
        let shown = self
            .checkout
            .as_ref()
            .map(|it| it.read(cx).cwd().to_owned());
        if shown.as_deref() == cwd {
            return;
        }
        self.checkout = cwd.map(|cwd| Checkout::of(cwd, cx));
        self._checkout = self
            .checkout
            .as_ref()
            .map(|checkout| cx.observe(checkout, |this, _, cx| this.on_checkout(cx)));
        cx.notify();
    }

    /// While something runs, its time moves on once a second.
    fn on_checkout(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let running = self.is_running(cx);
        if !running {
            self._clock = None;
        } else if self._clock.is_none() {
            self._clock = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            }));
        }
    }

    fn is_running(&self, cx: &App) -> bool {
        let checkout = self.checkout.as_ref();
        checkout.is_some_and(|checkout| checkout.read(cx).progress().is_some())
    }

    fn can_write(&self, cx: &App) -> bool {
        self.recorded || holds(cx, SOURCE_CONTROL_WRITE)
    }

    /// A new branch is worth making only when the thread can move to it.
    fn can_branch(&self, cx: &App) -> bool {
        self.can_write(cx) && (self.recorded || holds(cx, ORCHESTRATION_OPERATE))
    }

    fn status(&self, cx: &App) -> Option<Status> {
        self.checkout.as_ref()?.read(cx).status()
    }

    /// `runGitActionWithToast`: asks on the default branch, then runs.
    pub(super) fn start(
        &mut self,
        action: Action,
        message: Option<String>,
        files: Option<Vec<String>>,
        feature_branch: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let status = self.status(cx).unwrap_or_default();
        let request = Request {
            action,
            message,
            files,
            feature_branch,
            thread_id: None,
            project_id: None,
        };
        let asks = !feature_branch && status.local.is_default_ref;
        match status.local.ref_name.clone() {
            Some(branch) if asks && action.asks_on_default_branch() => {
                self.ask_default_branch(request, &status, &branch, window, cx);
            }
            _ => self.run(request, window, cx),
        }
    }

    fn run(&mut self, mut request: Request, window: &mut Window, cx: &mut Context<Self>) {
        let Some(checkout) = self.checkout.clone() else {
            return;
        };
        if !self.can_write(cx) || checkout.read(cx).is_busy() {
            return;
        }
        let place = Place::read(self.context.read(cx), cx);
        request.thread_id = place.thread.as_ref().map(|row| row.id().to_owned());
        request.project_id = place.project.as_ref().map(|row| row.id().to_owned());
        let on_branch = follow_branch(&self.context);
        let handle = window.window_handle();
        checkout.update(cx, |checkout, cx| {
            checkout.run(request, on_branch, handle, cx);
        });
    }

    fn ask_default_branch(
        &self,
        request: Request,
        status: &Status,
        branch: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = request.action;
        let has_changes = status.local.has_working_tree_changes;
        let commits = action.commits() && (action == Action::Commit || has_changes);
        let copy = rules::default_branch_copy(action, branch, commits, status.term());
        let no_branch = rules::no_feature_branch(action, branch, has_changes);
        let can_branch = self.can_branch(cx) && no_branch.is_none();
        let view = cx.weak_entity();
        let go = move |feature_branch: bool| {
            let (view, request) = (view.clone(), request.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                let request = Request {
                    feature_branch,
                    ..request.clone()
                };
                let _ = view.update(cx, |this, cx| this.run(request, window, cx));
            }
        };
        window.open_dialog(cx, move |dialog, _, cx| {
            let theme = Theme::installed(cx);
            dialog
                .title(copy.title.clone())
                .w(px(560.))
                .child(
                    v_flex()
                        .gap_2()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy.description.clone())
                        .children(no_branch.clone()),
                )
                .footer(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .flex_wrap()
                        .justify_end()
                        .child(
                            Button::new("git-default-abort")
                                .label(strings::ABORT)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("git-default-continue")
                                .label(copy.go_on.clone())
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(go(false)),
                        )
                        .child(
                            Button::new("git-default-branch")
                                .label(strings::ON_FEATURE_BRANCH)
                                .size(ButtonSize::Sm)
                                .disabled(!can_branch)
                                .on_click(go(true)),
                        ),
                )
        });
    }

    fn open_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(checkout) = self.checkout.clone() else {
            return;
        };
        let (actions, can_branch) = (cx.entity(), self.can_branch(cx));
        CommitDialog::open(actions, checkout, can_branch, window, cx);
    }

    fn pick(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if action == Action::Commit {
            self.open_commit(window, cx);
        } else {
            self.start(action, None, None, false, window, cx);
        }
    }

    fn run_quick(&mut self, quick: &Quick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(checkout) = self.checkout.clone() else {
            return;
        };
        match quick {
            Quick::Run(action) => self.start(*action, None, None, false, window, cx),
            Quick::Pull => {
                let handle = window.window_handle();
                checkout.update(cx, |checkout, cx| checkout.pull(handle, cx));
            }
            Quick::Publish => PublishDialog::open(checkout, window, cx),
            Quick::Hint(_) => {}
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(checkout) = self.checkout.clone().filter(|_| !self.recorded) {
            checkout.update(cx, |checkout, cx| checkout.refresh(cx));
        }
    }

    fn menu(&self, view: &Entity<Self>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(checkout) = &self.checkout else {
            return menu;
        };
        let checkout = checkout.read(cx);
        let status = checkout.status();
        let can_write = self.can_write(cx);
        let mut menu = menu;
        for item in rules::menu_items(status.as_ref(), checkout.is_busy()) {
            let icon = match item.action {
                Action::Commit => IconName::GitCommitHorizontal,
                Action::Push => IconName::CloudUpload,
                _ => IconName::GitPullRequest,
            };
            let entry = match item.disabled {
                // The reason stands under the entry, where the keyboard finds it too.
                Some(reason) => two_lines(item.label, reason),
                None => PopupMenuItem::new(item.label).disabled(!can_write),
            };
            let (view, action) = (view.clone(), item.action);
            menu = menu.item(entry.icon(icon).on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.pick(action, window, cx));
            }));
        }
        let Some(status) = status else {
            return note(menu, checkout.error());
        };
        if can_write && !status.local.has_primary_remote {
            let checkout = self.checkout.clone();
            menu = menu.item(
                PopupMenuItem::new(strings::PUBLISH_MENU)
                    .icon(IconName::CloudUpload)
                    .on_click(move |_, window, cx| {
                        if let Some(checkout) = checkout.clone() {
                            PublishDialog::open(checkout, window, cx);
                        }
                    }),
            );
        }
        let remote = &status.remote;
        if status.local.ref_name.is_none() {
            menu = note(menu, Some(&status.term().fill(strings::DETACHED)));
        } else if !status.local.has_working_tree_changes
            && remote.behind_count > 0
            && remote.ahead_count == 0
        {
            menu = note(menu, Some(strings::BEHIND));
        }
        note(menu, checkout.error())
    }

    fn render_row(
        &self,
        quick: rules::QuickAction,
        icon: IconName,
        blocked: Option<String>,
        has_menu: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let label = quick.label.clone();
        let hint = blocked.clone().unwrap_or_else(|| label.clone());
        let content = row::content(row::icon(icon, theme), label.clone(), theme);
        h_flex()
            .id("git-actions-row")
            .role(Role::Group)
            .aria_label("Git actions")
            .w_full()
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if *over {
                    this.refresh(cx);
                }
            }))
            .child(
                div()
                    .id("git-row-hint")
                    .flex_1()
                    .min_w_0()
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .child(
                        row::button("git-row", label, content)
                            .disabled(blocked.is_some())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_quick(&quick.quick, window, cx);
                            })),
                    ),
            )
            .child(
                row::more("git-row-options", strings::OPTIONS)
                    .disabled(!has_menu)
                    .dropdown_menu(move |menu, _, cx| view.read(cx).menu(&view, menu, cx)),
            )
            .into_any_element()
    }

    fn render_running(&self, theme: &Theme, cx: &App) -> Option<AnyElement> {
        let checkout = self.checkout.as_ref()?.read(cx);
        let line = |text: &str| {
            div()
                .truncate()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(text.to_owned())
        };
        let body = if let Some(progress) = checkout.progress() {
            h_flex()
                .gap_2()
                .child(Spinner::new("git-progress").size(SpinnerSize::Xs))
                .child(
                    v_flex()
                        .min_w_0()
                        .child(div().truncate().child(progress.label.clone()))
                        .children(progress.output.as_deref().map(line)),
                )
                .child(line(&rules::elapsed(progress.since_ms, now_ms())))
        } else {
            let success = checkout.success()?;
            h_flex()
                .gap_2()
                .child(
                    Icon::new(IconName::Check)
                        .size(px(14.))
                        .text_color(theme.colors.success),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .child(div().truncate().child(success.title.clone()))
                        .children(success.detail.as_deref().map(line)),
                )
        };
        Some(
            body.id("git-running")
                .role(Role::Status)
                .min_w_0()
                .max_w(px(320.))
                .px_2()
                .py_1()
                .into_any_element(),
        )
    }
}

/// An entry that cannot be used, with the reason below its name.
fn two_lines(label: String, reason: String) -> PopupMenuItem {
    let name = format!("{label}, {reason}");
    PopupMenuItem::element(move |_, cx| {
        let theme = Theme::installed(cx);
        v_flex()
            .max_w(px(300.))
            .child(label.clone())
            .child(div().text_xs().whitespace_normal().child(reason.clone()))
    })
    .accessibility_label(name)
    .disabled(true)
}

fn note(menu: PopupMenu, text: Option<&str>) -> PopupMenu {
    match text {
        Some(text) => {
            let text = text.to_owned();
            let name = text.clone();
            menu.item(
                PopupMenuItem::element(move |_, cx| {
                    let theme = Theme::installed(cx);
                    div()
                        .max_w(px(300.))
                        .whitespace_normal()
                        .text_xs()
                        .text_color(theme.colors.warning_foreground)
                        .child(text.clone())
                })
                .accessibility_label(name)
                .disabled(true),
            )
        }
        None => menu,
    }
}

/// Moves the thread, or the new one, to a branch that a commit was made on.
fn follow_branch(context: &Entity<ThreadContext>) -> OnBranch {
    let context = context.downgrade();
    Rc::new(move |branch, cx| {
        let _ = context.update(cx, |context, cx| {
            let Some(thread_id) = context.thread_id().map(str::to_owned) else {
                let mut new_thread = context.new_thread().clone();
                new_thread.branch = Some(branch);
                context.set_new_thread(new_thread, cx);
                return;
            };
            let place = Place::read(context, cx);
            if place.branch.as_deref() == Some(branch.as_str()) {
                return;
            }
            let command = serde_json::json!({
                "type": "thread.metadata.update",
                "threadId": thread_id,
                "branch": branch,
                "expectedBranch": place.branch,
            });
            dispatch(cx, command, |_, _, _| {});
        });
    })
}

impl Render for GitActions {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let Some(checkout) = self.checkout.clone() else {
            return div().into_any_element();
        };
        if let Some(running) = self.render_running(&theme, cx) {
            return running;
        }
        let checkout = checkout.read(cx);
        let can_write = self.can_write(cx);
        let wide = self.look == Look::Row;
        if checkout.local().is_some_and(|local| !local.is_repo) {
            let initializing = checkout.is_initializing();
            return Button::new("git-initialize")
                .icon(IconName::GitBranchPlus)
                .label(if initializing {
                    strings::INITIALIZING
                } else {
                    strings::INITIALIZE
                })
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .disabled(!can_write || initializing)
                .on_click(cx.listener(|this, _, window, cx| {
                    let handle = window.window_handle();
                    if let Some(checkout) = &this.checkout {
                        checkout.update(cx, |checkout, cx| checkout.initialize(handle, cx));
                    }
                }))
                .into_any_element();
        }
        let status = checkout.status();
        let quick = rules::quick_action(status.as_ref(), checkout.is_busy());
        let blocked = if can_write {
            match &quick.quick {
                Quick::Hint(reason) => Some(reason.clone()),
                _ => None,
            }
        } else {
            Some(strings::CANNOT_WRITE.to_owned())
        };
        let icon = match &quick.quick {
            Quick::Pull => IconName::CloudDownload,
            Quick::Publish => IconName::CloudUpload,
            Quick::Run(Action::Push | Action::CommitPush) => IconName::CloudUpload,
            Quick::Run(Action::CreateRequest | Action::CommitPushRequest) => {
                IconName::GitPullRequest
            }
            _ => IconName::GitCommitHorizontal,
        };
        let has_menu = status.is_some() || checkout.error().is_some();
        if wide {
            return self.render_row(quick, icon, blocked, has_menu, &theme, cx);
        }
        let view = cx.entity();
        let hint = blocked.clone().unwrap_or_else(|| quick.label.clone());
        let main = Button::new("git-quick")
            .icon(icon)
            .label(quick.label.clone())
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Xs)
            .disabled(blocked.is_some())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.run_quick(&quick.quick, window, cx);
            }));
        h_flex()
            .id("git-actions")
            .role(Role::Group)
            .aria_label("Git actions")
            .flex_shrink_0()
            .rounded(theme.sizes.control_radius)
            // An edit in a terminal publishes no status, so the pointer coming here asks.
            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                if *over {
                    this.refresh(cx);
                }
            }))
            .child(
                div()
                    .id("git-quick-hint")
                    // A disabled button takes no pointer, so its reason stands around it.
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .child(main),
            )
            .child(
                KitButton::new("git-options")
                    .icon(IconName::ChevronDown)
                    .ghost()
                    .xsmall()
                    .accessibility_label(strings::OPTIONS)
                    .tooltip(strings::OPTIONS)
                    .disabled(!has_menu)
                    .dropdown_menu(move |menu, _, cx| view.read(cx).menu(&view, menu, cx)),
            )
            .into_any_element()
    }
}
