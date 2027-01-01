//! Screen A10 (Agents: overview and sessions): the panel beside a conversation
//! (`TeamOverview.tsx`). The sessions are in `session.rs`.

pub mod session;
mod strings;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::strings as s;
use super::confirm::{Answer, Confirm};
use super::kit::{self, AvatarSize, panel_section, pressable};
use super::list::badge;
use super::member::progress;
use super::menus::{self, Place, TeamAccess};
use super::rules::RulesPanel;
use super::strings::{CONFIRM, UNDO, count, with};
use super::team_edit::details::{self, EditTeam};
use super::team_edit::picker::{MemberPicker, Picked};
use super::workspace::document::{
    self as document, MemberBadge, Status, flag, list, manager_id, member_badge, number,
    shown_status, some_text, text,
};
use super::workspace::lock::lock_reason;
use super::workspace::providers::harness_label;
use super::workspace::team_form::{Entry, build_members};
use super::workspace::{Conversation, PageEvent, Workspace, edits, runs};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "A10";
pub const IMPLEMENTED: bool = true;

/// How many rules the panel lists before its Rules page has to show the rest.
const RULES_SHOWN: usize = 3;

/// This part has no address of its own; it opens on the Agents page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::render(shell, window, cx)
}

/// What the panel shows: the conversation itself, or a page opened from it.
enum View {
    Main,
    Rules(Entity<RulesPanel>),
    Add(Entity<MemberPicker>, Vec<Entry>),
}

pub struct Overview {
    workspace: Entity<Workspace>,
    conversation: Conversation,
    view: View,
    failed_only: bool,
    members_open: bool,
    advanced_open: bool,
    access: Entity<TeamAccess>,
    dialog: Option<Entity<EditTeam>>,
    confirm: Option<Entity<Confirm>>,
    _workspace: Subscription,
}

type Act = fn(&mut Overview, &str, &mut Window, &mut Context<Overview>);

impl Overview {
    pub fn new(
        workspace: Entity<Workspace>,
        conversation: Conversation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe(&workspace, |_, _, cx| cx.notify());
        let access = {
            let (workspace, team) = (workspace.clone(), conversation.id().to_owned());
            cx.new(|cx| TeamAccess::new(workspace, team, Place::Form, cx))
        };
        Self {
            workspace,
            conversation,
            view: View::Main,
            failed_only: false,
            members_open: true,
            advanced_open: false,
            access,
            dialog: None,
            confirm: None,
            _workspace: follow,
        }
    }

    pub fn open_rules(&mut self, cx: &mut Context<Self>) {
        let (workspace, team) = (self.workspace.clone(), self.team().to_owned());
        self.view = View::Rules(cx.new(|cx| RulesPanel::new(workspace, team, cx)));
        cx.notify();
    }

    pub fn edit_rule(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_rules(cx);
        if let View::Rules(rules) = &self.view {
            rules.update(cx, |rules, cx| rules.write(Some(id.to_owned()), window, cx));
        }
    }

    pub fn show_failed(&mut self, failed_only: bool, cx: &mut Context<Self>) {
        self.view = View::Main;
        self.failed_only = failed_only;
        self.members_open = true;
        cx.notify();
    }

    fn team(&self) -> &str {
        self.conversation.id()
    }

    fn tell(&self, event: PageEvent, cx: &mut Context<Self>) {
        self.workspace.update(cx, |_, cx| cx.emit(event));
    }

    pub fn open_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let picker = cx.new(|cx| MemberPicker::new(workspace, window, cx).existing_only());
        cx.subscribe(&picker, |this, _, Picked(picked), cx| {
            if let View::Add(_, members) = &mut this.view {
                members.clone_from(picked);
            }
            cx.notify();
        })
        .detach();
        self.view = View::Add(picker, Vec::new());
        cx.notify();
    }

    fn add_members(&mut self, cx: &mut Context<Self>) {
        let View::Add(_, entries) = std::mem::replace(&mut self.view, View::Main) else {
            return;
        };
        let doc = self.workspace.read(cx).doc();
        let Some(group) = document::group(doc, self.team()) else {
            return;
        };
        let mode = some_text(group, "defaultExecutionMode").map(str::to_owned);
        let mut members = build_members(
            doc,
            self.team(),
            manager_id(group).unwrap_or_default(),
            &entries,
        );
        // A team with an access level set gives it to members added later.
        if let Some(mode) = mode {
            for member in &mut members {
                member["executionMode"] = json!(mode);
                member["followsTeamAccess"] = json!(true);
            }
        }
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(
                move |doc| {
                    for member in &members {
                        edits::add_agent(doc, member);
                    }
                },
                cx,
            );
        });
        cx.notify();
    }

    pub fn edit_team(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (workspace, team) = (self.workspace.clone(), self.team().to_owned());
        let dialog = cx.new(|cx| EditTeam::new(workspace, team, window, cx));
        cx.subscribe(&dialog, |this, _, _: &details::Closed, cx| {
            this.dialog = None;
            cx.notify();
        })
        .detach();
        self.dialog = Some(dialog);
        cx.notify();
    }

    fn ask_remove(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(member) = document::agent(self.workspace.read(cx).doc(), id) else {
            return;
        };
        let name = text(member, "name").to_owned();
        let title = with(s::REMOVE_TITLE, "name", &name);
        let detail = with(s::REMOVE_DETAIL, "name", &name);
        let confirm = cx.new(|cx| Confirm::new(title, detail, CONFIRM, window, cx));
        let id = id.to_owned();
        cx.subscribe(&confirm, move |this, _, answer: &Answer, cx| {
            this.confirm = None;
            if matches!(answer, Answer::Confirmed(_)) {
                let id = id.clone();
                this.workspace.update(cx, |workspace, cx| {
                    workspace.edit(move |doc| edits::remove_from_team(doc, &id), cx);
                });
            }
            cx.notify();
        })
        .detach();
        self.confirm = Some(confirm);
        cx.notify();
    }

    fn make_manager(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        let patch = json!({ "leaderId": id, "deputyId": id });
        let team = self.team().to_owned();
        self.workspace.update(cx, |workspace, cx| {
            workspace.update_group(&team, patch, cx);
        });
    }

    fn open_member(&mut self, id: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.tell(PageEvent::OpenDetails(id.to_owned()), cx);
    }

    fn quick_action(
        &self,
        icon: IconName,
        label: &'static str,
        disabled: bool,
        theme: &Theme,
        cx: &Context<Self>,
        act: Act,
    ) -> AnyElement {
        let (accent, words) = (theme.colors.accent, theme.colors.foreground);
        let face = div()
            .size(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.sizes.radius_lg)
            .bg(theme.colors.muted)
            .text_color(theme.colors.foreground)
            .when(!disabled, |this| {
                this.group_hover(label, move |style| style.bg(accent))
            })
            .child(Icon::new(icon).size_4());
        let look = |this: Div| {
            this.w(px(64.))
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .py_1()
                .rounded(theme.sizes.radius_lg)
                .text_size(theme.typography.text_3xs)
                .line_height(px(14.))
                .text_color(theme.colors.muted_foreground)
        };
        if disabled {
            return look(div())
                .opacity(0.5)
                .child(face)
                .child(label)
                .into_any_element();
        }
        div()
            .group(label)
            .child(
                pressable(label, theme)
                    .aria_label(label)
                    .rounded(theme.sizes.radius_lg)
                    .hover(move |style| style.text_color(words))
                    .on_click(cx.listener(move |this, _, window, cx| act(this, "", window, cx)))
                    .child(look(div()).child(face).child(label)),
            )
            .into_any_element()
    }

    fn head(&self, group: &Value, can_edit: bool, theme: &Theme, cx: &Context<Self>) -> Div {
        let name = text(group, "name").to_owned();
        let face = kit::avatar(
            &name,
            text(group, "color"),
            some_text(group, "avatar"),
            AvatarSize::Lg,
            true,
            theme,
        );
        let title = div()
            .min_w_0()
            .truncate()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .child(name);
        let head = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .px_3()
            .pt_4()
            .pb_3();
        if !can_edit {
            return head.child(face).child(title);
        }
        let lock = lock_reason(self.workspace.read(cx).doc(), text(group, "id"));
        head.child(
            pressable("team-avatar", theme)
                .aria_label(s::CHANGE_AVATAR)
                .group("team-avatar")
                .relative()
                .rounded_full()
                .on_click(cx.listener(|this, _, window, cx| this.edit_team(window, cx)))
                .child(face)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.colors.background.opacity(0.6))
                        .opacity(0.)
                        .group_hover("team-avatar", |style| style.opacity(1.))
                        .child(Icon::new(IconName::ImageUp).size_5()),
                ),
        )
        .child(
            pressable("team-name", theme)
                .aria_label(s::RENAME_TEAM)
                .max_w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .rounded(theme.sizes.radius_md)
                .px_1()
                .on_click(cx.listener(|this, _, window, cx| this.edit_team(window, cx)))
                .child(title)
                .child(
                    Icon::new(IconName::Pencil)
                        .size(px(14.))
                        .text_color(theme.colors.muted_foreground),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .justify_center()
                .gap_1()
                .pt_1()
                .child(self.quick_action(
                    IconName::UserPlus,
                    s::ADD_AGENT,
                    false,
                    theme,
                    cx,
                    |this, _, window, cx| this.open_add(window, cx),
                ))
                .child(self.quick_action(
                    IconName::Workflow,
                    s::WORKFLOW,
                    lock.is_some(),
                    theme,
                    cx,
                    |this, _, _, cx| this.tell(PageEvent::DesignWorkflow, cx),
                ))
                .child(self.quick_action(
                    IconName::ListChecks,
                    s::RULES,
                    false,
                    theme,
                    cx,
                    |this, _, _, cx| this.open_rules(cx),
                ))
                .child(self.quick_action(
                    IconName::Settings,
                    s::SETTINGS,
                    false,
                    theme,
                    cx,
                    |this, _, _, cx| {
                        let path = format!("/agents/teams/{}/settings", this.team());
                        crate::shell::navigate(&path, cx);
                    },
                )),
        )
        .when_some(lock, |this, lock| {
            this.child(
                div()
                    .text_center()
                    .text_size(theme.typography.text_3xs)
                    .line_height(px(14.))
                    .text_color(theme.colors.muted_foreground)
                    .child(lock),
            )
        })
    }

    fn fold(
        &self,
        id: &'static str,
        title: String,
        open: bool,
        theme: &Theme,
        cx: &Context<Self>,
        toggle: fn(&mut Self),
    ) -> AnyElement {
        pressable(id, theme)
            .aria_label(title.clone())
            .aria_expanded(open)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .rounded(theme.sizes.radius_md)
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .on_click(cx.listener(move |this, _, _, cx| {
                toggle(this);
                cx.notify();
            }))
            .child(title)
            .child(
                Icon::new(if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size_4()
                .text_color(theme.colors.muted_foreground),
            )
            .into_any_element()
    }

    fn member_menu(&self, group: &Value, member: &Value, cx: &Context<Self>) -> impl IntoElement {
        let id = text(member, "id").to_owned();
        let doc = self.workspace.read(cx).doc();
        let can_leave = edits::can_leave_team(doc, &id);
        let is_manager = manager_id(group) == Some(&id);
        let leads = is_manager || some_text(group, "leaderId") == Some(&id);
        let view = cx.weak_entity();
        KitButton::new(SharedString::from(format!("member-menu-{id}")))
            .ghost()
            .with_size(Size::Small)
            .icon(IconName::Ellipsis)
            .accessibility_label(with(s::ACTIONS_FOR, "name", text(member, "name")))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let item = |icon, label, act: Act| {
                    let (view, id) = (view.clone(), id.clone());
                    PopupMenuItem::new(label)
                        .icon(icon)
                        .on_click(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| act(this, &id, window, cx));
                        })
                };
                menu.max_w(px(288.))
                    .item(item(IconName::Pencil, s::EDIT_AGENT, Self::open_member))
                    .when(!is_manager, |menu| {
                        menu.item(item(IconName::Shield, s::MAKE_MANAGER, Self::make_manager))
                    })
                    .item(
                        item(IconName::Ungroup, s::REMOVE_FROM_TEAM, Self::ask_remove)
                            .danger()
                            .disabled(!can_leave),
                    )
                    .when(!can_leave, |menu| {
                        menu.label(if leads {
                            s::IS_MANAGER
                        } else {
                            s::TEAM_IS_WORKING
                        })
                    })
            })
    }

    fn member_row(
        &self,
        group: &Value,
        member: &Value,
        can_edit: bool,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let workspace = self.workspace.read(cx);
        let id = text(member, "id").to_owned();
        let name = text(member, "name").to_owned();
        let status = shown_status(workspace.doc(), member);
        let role = text(member, "role");
        let muted = theme.colors.muted_foreground;
        let hover = theme.colors.accent.opacity(0.6);
        let opened = id.clone();
        let button = pressable(SharedString::from(format!("member-{id}")), theme)
            .aria_label(name.clone())
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(10.))
            .rounded(theme.sizes.radius_lg)
            .p_2()
            .when(!can_edit, |this| this.opacity(0.6))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_member(&opened, window, cx);
            }))
            .child(kit::avatar(
                &name,
                text(member, "color"),
                some_text(member, "avatar"),
                AvatarSize::Md,
                false,
                theme,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .line_height(px(16.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name),
                            )
                            .children(member_badge(group, &id).map(|held| badge(held, theme)))
                            .when(flag(member, "pausedByUser"), |this| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .rounded_full()
                                        .bg(theme.colors.muted)
                                        .px(px(6.))
                                        .py(px(1.))
                                        .text_size(theme.typography.text_4xs)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(muted)
                                        .child(s::PAUSED),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .text_size(theme.typography.text_3xs)
                            .line_height(px(14.))
                            .text_color(muted)
                            .when(!matches!(role, "" | "Member" | "Manager"), |this| {
                                this.child(div().min_w_0().truncate().child(role.to_owned()))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .child(kit::provider_model(workspace.providers(), member)),
                            ),
                    ),
            )
            .child(kit::status_pill(
                status,
                0,
                workspace.waits_for_you(member),
                theme,
            ));
        let change = (status == Status::Failed && can_edit)
            .then(|| {
                menus::model(
                    SharedString::from(format!("change-model-{id}")),
                    Some(s::CHANGE_MODEL),
                    Place::Form,
                    &self.workspace,
                    member,
                    cx,
                )
            })
            .flatten();
        let retry = (status != Status::Completed && can_edit)
            .then(|| {
                let key = SharedString::from(format!("retry-{id}"));
                retry_button(key, &self.workspace, member, cx)
            })
            .flatten();
        let again = (retry.is_some() || change.is_some()).then(|| {
            div()
                .flex()
                .gap(px(6.))
                .pl(px(54.))
                .pb_2()
                .children(retry)
                .children(change)
        });
        div()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded(theme.sizes.radius_lg)
                    .pr_1()
                    .hover(move |style| style.bg(hover))
                    .child(button)
                    .when(can_edit, |this| {
                        this.child(self.member_menu(group, member, cx))
                    }),
            )
            .children(again)
    }

    fn members(&self, group: &Value, can_edit: bool, theme: &Theme, cx: &Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let all = document::members(doc, self.team());
        let failed = |member: &Value| shown_status(doc, member) == Status::Failed;
        let mut shown: Vec<&Value> = if self.failed_only {
            all.iter()
                .copied()
                .filter(|member| failed(member))
                .collect()
        } else {
            all.clone()
        };
        // What waits for the user comes first: open questions and approvals, then failures.
        shown.sort_by_key(|member| {
            if workspace.waits_for_you(member) {
                0
            } else if failed(member) {
                1
            } else {
                2
            }
        });
        let section = panel_section(None, None, theme).child(self.fold(
            "members-fold",
            with(s::MEMBERS, "count", &all.len().to_string()),
            self.members_open,
            theme,
            cx,
            |this| this.members_open = !this.members_open,
        ));
        if !self.members_open {
            return section;
        }
        let small = || {
            div()
                .text_size(theme.typography.text_3xs)
                .text_color(theme.colors.muted_foreground)
        };
        let you = !self.failed_only && flag(group, "ownerIsUser");
        section.child(
            div()
                .mx(px(-8.))
                .pt_2()
                .when(self.failed_only, |this| {
                    this.child(
                        div()
                            .mb(px(6.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(theme.sizes.radius_lg)
                            .bg(theme.colors.muted.opacity(0.6))
                            .px_2()
                            .py(px(6.))
                            .child(
                                small()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .child(count(shown.len(), "failed member")),
                            )
                            .child(
                                Button::new("show-all-members")
                                    .label(s::SHOW_ALL)
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Sm)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.show_failed(false, cx)),
                                    ),
                            ),
                    )
                    .when(shown.is_empty(), |this| {
                        this.child(small().p_2().child(s::NO_FAILED))
                    })
                })
                .when(you, |this| {
                    this.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .p_2()
                            .child(
                                div()
                                    .size(px(36.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(theme.colors.primary.opacity(0.15))
                                    .text_color(theme.colors.primary)
                                    .child(Icon::new(IconName::Crown).size_4()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(s::YOU),
                            )
                            .child(badge(MemberBadge::Leader, theme).ml(px(-6.))),
                    )
                })
                .children(
                    shown
                        .into_iter()
                        .map(|member| self.member_row(group, member, can_edit, theme, cx)),
                ),
        )
    }

    fn rules(&self, group: &Value, theme: &Theme, cx: &Context<Self>) -> Div {
        let (rules, files) = (list(group, "rules"), list(group, "ruleFiles"));
        let total = rules.len() + files.len();
        let title = with(s::RULES_COUNT, "count", &total.to_string());
        let muted = theme.colors.muted_foreground;
        let row = |lead: AnyElement, words: &str| {
            div()
                .min_h(px(32.))
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(div().w(px(20.)).flex_none().text_color(muted).child(lead))
                .child(div().min_w_0().truncate().child(words.to_owned()))
        };
        let shown = rules.len().min(RULES_SHOWN);
        panel_section(None, None, theme)
            .child(
                pressable("open-rules", theme)
                    .aria_label(title.clone())
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .rounded(theme.sizes.radius_md)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_click(cx.listener(|this, _, _, cx| this.open_rules(cx)))
                    .child(title)
                    .child(Icon::new(IconName::ChevronRight).size_4().text_color(muted)),
            )
            .child(
                div()
                    .pt_2()
                    .when(total == 0, |this| {
                        this.child(div().text_xs().text_color(muted).child(s::NO_RULES))
                    })
                    .children(rules.iter().take(shown).enumerate().map(|(at, rule)| {
                        row((at + 1).to_string().into_any_element(), text(rule, "text"))
                    }))
                    .children(files.iter().take(RULES_SHOWN - shown).map(|file| {
                        let icon = Icon::new(IconName::FileText).size_4();
                        row(icon.into_any_element(), text(file, "name"))
                    })),
            )
    }

    fn permissions(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let row = |label: &'static str, hint: &'static str, control: AnyElement| {
            div()
                .min_h(px(56.))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .py(px(6.))
                .child(
                    div().min_w_0().child(div().text_xs().child(label)).child(
                        div()
                            .text_size(theme.typography.text_3xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(hint),
                    ),
                )
                .child(div().flex_none().child(control))
        };
        let plans = menus::manager_mode(&self.workspace, self.team(), Place::Form, cx);
        panel_section(Some(s::PERMISSIONS.into()), None, theme)
            .child(row(
                s::COMMANDS,
                s::COMMANDS_HINT,
                self.access.clone().into_any_element(),
            ))
            .children(plans.map(|plans| row(s::PLANS, s::PLANS_HINT, plans)))
    }

    fn adding(
        &self,
        picker: &Entity<MemberPicker>,
        picked: usize,
        group: &Value,
        cx: &Context<Self>,
    ) -> Div {
        let parent = manager_id(group).map_or_else(String::new, |id| format!("&parent={id}"));
        let create = format!("/agents/new?type=agent&groupId={}{parent}", self.team());
        let back = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.view = View::Main;
            cx.notify();
        });
        let cancel = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
            this.view = View::Main;
            cx.notify();
        });
        div()
            .pt_3()
            .px(px(10.))
            .pb_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        IconButton::new("add-back", IconName::ArrowLeft)
                            .label(s::BACK_TO_MEMBERS)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .on_click(back),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(s::ADD_AGENT),
                    ),
            )
            .child(picker.clone())
            .child(
                Button::new("add-create")
                    .label(s::CREATE_NEW)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(move |_, _, cx| crate::shell::navigate(&create, cx)),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("add-cancel")
                            .label(s::CANCEL)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::Sm)
                            .on_click(cancel),
                    )
                    .child(
                        Button::new("add-members")
                            .label(if picked > 1 {
                                with(s::ADD_AGENTS, "count", &picked.to_string())
                            } else {
                                s::ADD_AGENT.to_owned()
                            })
                            .icon(IconName::Plus)
                            .size(ButtonSize::Sm)
                            .disabled(picked == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.add_members(cx))),
                    ),
            )
    }

    fn agent_head(&self, agent: &Value, can_edit: bool, theme: &Theme, cx: &Context<Self>) -> Div {
        let workspace = self.workspace.read(cx);
        let name = text(agent, "name").to_owned();
        let detail = some_text(agent, "description")
            .or_else(|| some_text(agent, "specialization"))
            .unwrap_or(s::SPECIALIST)
            .to_owned();
        let provider = text(agent, "providerLabel").to_owned();
        let model = super::workspace::providers::model_label(
            workspace.providers(),
            text(agent, "providerInstanceId"),
            text(agent, "model"),
        );
        let model = if model.is_empty() {
            text(agent, "harness").to_owned()
        } else {
            model
        };
        let small = || {
            div()
                .text_size(theme.typography.text_3xs)
                .text_color(theme.colors.muted_foreground)
        };
        let id = text(agent, "id").to_owned();
        div()
            .border_b_1()
            .border_color(theme.colors.border)
            .p_3()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(kit::avatar(
                        &name,
                        text(agent, "color"),
                        some_text(agent, "avatar"),
                        AvatarSize::Lg,
                        false,
                        theme,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name),
                            )
                            .child(
                                small()
                                    .mt(px(2.))
                                    .line_height(relative(1.625))
                                    .line_clamp(2)
                                    .child(detail),
                            ),
                    )
                    .child(kit::status_pill(
                        shown_status(workspace.doc(), agent),
                        0,
                        workspace.waits_for_you(agent),
                        theme,
                    )),
            )
            .child(
                small()
                    .mt_3()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().truncate().child(provider))
                    .child("•")
                    .child(div().truncate().child(model)),
            )
            .child(
                div().mt_3().flex().flex_col().child(
                    Button::new("agent-details")
                        .label(s::DETAILS_AND_SETTINGS)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .disabled(!can_edit)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_member(&id, window, cx);
                        })),
                ),
            )
    }

    fn agent_body(&self, agent: &Value, theme: &Theme, cx: &Context<Self>) -> Div {
        let doc = self.workspace.read(cx).doc();
        let id = text(agent, "id");
        let muted = theme.colors.muted_foreground;
        let tiny = |words: String| {
            div()
                .text_size(theme.typography.text_4xs)
                .text_color(muted)
                .child(words)
        };
        let done = number(agent, "progress");
        let events: Vec<&Value> = list(doc, "events")
            .iter()
            .rev()
            .filter(|event| text(event, "agentId") == id)
            .take(4)
            .collect();
        let small = theme.typography.text_3xs;
        let cell = |title: &'static str, value: String| {
            div()
                .flex_1()
                .min_w_0()
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(theme.colors.border.opacity(0.7))
                .p_2()
                .text_size(small)
                .child(tiny(title.to_owned()))
                .child(
                    div()
                        .mt(px(2.))
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(value),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .child(
                div()
                    .rounded(theme.sizes.radius_lg)
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.7))
                    .bg(theme.colors.card.opacity(0.5))
                    .p(px(10.))
                    .child(tiny(s::CURRENT_TASK.to_owned()))
                    .child(
                        div().mt_1().text_xs().child(
                            some_text(agent, "currentTask")
                                .unwrap_or(s::NO_TASK)
                                .to_owned(),
                        ),
                    )
                    .child(progress(done, theme.colors.primary, theme).mt_2())
                    .child(tiny(with(s::COMPLETE, "count", &done.to_string())).mt_1()),
            )
            .child(
                div()
                    .child(tiny(s::RECENT_ACTIVITY.to_owned()).mb_1())
                    .when(events.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(small)
                                .text_color(muted)
                                .child(s::NO_ACTIVITY),
                        )
                    })
                    .children(events.into_iter().map(|event| {
                        div()
                            .truncate()
                            .text_size(small)
                            .text_color(muted)
                            .child(text(event, "text").to_owned())
                    })),
            )
            .child(
                div()
                    .child(self.fold(
                        "agent-advanced",
                        s::ADVANCED.to_owned(),
                        self.advanced_open,
                        theme,
                        cx,
                        |this| this.advanced_open = !this.advanced_open,
                    ))
                    .when(self.advanced_open, |this| {
                        this.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(cell(s::HARNESS, harness_label(agent).to_owned()))
                                .child(cell(
                                    s::DELEGATION,
                                    number(agent, "maxDelegationDepth").to_string(),
                                )),
                        )
                    }),
            )
    }

    fn deleted_bar(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.muted.opacity(0.4))
            .px_3()
            .py_2()
            .text_size(theme.typography.text_3xs)
            .text_color(theme.colors.muted_foreground)
            .child(Icon::new(IconName::Undo2).size(px(14.)))
            .child(div().flex_1().min_w_0().child(s::TEAM_DELETED))
            .child(
                Button::new("overview-undo")
                    .label(UNDO)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let team = this.team().to_owned();
                        this.workspace.update(cx, |workspace, cx| {
                            workspace.edit(move |doc| edits::restore_group(doc, &team), cx);
                        });
                    })),
            )
    }
}

impl Render for Overview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let (group, agent) = match &self.conversation {
            Conversation::Team(id) => (document::group(doc, id).cloned(), None),
            Conversation::Agent(id) => (None, document::agent(doc, id).cloned()),
        };
        let deleted = group.as_ref().is_some_and(document::is_deleted);
        let can_edit = workspace.can_edit() && !deleted;
        let on_rules = matches!(self.view, View::Rules(_));
        let title = match (&group, on_rules) {
            (Some(_), true) => s::RULES,
            (Some(_), false) => s::TEAM,
            (None, _) => s::AGENT_DETAILS,
        };
        let header = div()
            .h(px(44.))
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(theme.colors.border)
            .px_3()
            .when(on_rules, |this| {
                this.child(
                    IconButton::new("overview-back", IconName::ArrowLeft)
                        .label(s::BACK_TO_TEAM)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.view = View::Main;
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .px_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                IconButton::new("overview-close", IconName::X)
                    .label(s::CLOSE_OVERVIEW)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.tell(PageEvent::CloseOverview, cx)),
                    ),
            );
        let mut body = div()
            .id("overview-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        if let Some(group) = &group {
            body = match &self.view {
                View::Rules(rules) => body.child(rules.clone()),
                View::Add(picker, members) if can_edit => {
                    body.child(self.adding(picker, members.len(), group, cx))
                }
                _ => body
                    .child(self.head(group, can_edit, &theme, cx))
                    .child(self.members(group, can_edit, &theme, cx))
                    .child(self.rules(group, &theme, cx))
                    .child(self.permissions(&theme, cx))
                    .when(can_edit, |this| {
                        this.child(
                            panel_section(None, None, &theme).child(
                                div().flex().child(
                                    Button::new("overview-delete")
                                        .label(s::DELETE_TEAM)
                                        .icon(IconName::Trash)
                                        .variant(ButtonVariant::DestructiveOutline)
                                        .size(ButtonSize::Xs)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            let event =
                                                PageEvent::Delete(this.conversation.clone());
                                            this.tell(event, cx);
                                        })),
                                ),
                            ),
                        )
                    }),
            };
        } else if let Some(agent) = &agent {
            body = body
                .child(self.agent_head(agent, can_edit, &theme, cx))
                .child(self.agent_body(agent, &theme, cx));
        }
        div()
            .w(px(300.))
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(header)
            .when(deleted && workspace.can_edit(), |this| {
                this.child(self.deleted_bar(&theme, cx))
            })
            .child(body)
            .children(self.dialog.clone())
            .children(self.confirm.clone())
    }
}

/// Runs a member's failed request again. `None` when its last request did not fail.
fn retry_button(
    key: SharedString,
    workspace: &Entity<Workspace>,
    agent: &Value,
    cx: &App,
) -> Option<Button> {
    let request = runs::failed_request(workspace.read(cx).doc(), text(agent, "id"))?.to_owned();
    let workspace = workspace.clone();
    Some(
        Button::new(key)
            .icon(IconName::RotateCcw)
            .label(s::RETRY)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .on_click(move |_, _, cx| {
                workspace.update(cx, |workspace, cx| workspace.retry(&request, cx));
            }),
    )
}
