//! The settings of a team and its manager (`ManagerSettingsPanel.tsx`). A new team and the team
//! settings window show the same ones.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::fields::controls::{Choice, Group, Press, as_model_picker, caption};
use super::super::fields::strings as f;
use super::super::kit::pressable;
use super::super::strings::with;
use super::super::workspace::Workspace;
use super::super::workspace::document::{flag, list, some_text, text};
use super::super::workspace::form::{self, EXECUTION_MODES, mode_label};
use super::super::workspace::providers::model_label;
use super::super::workspace::team_form::manager_defaults;
use super::strings as s;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, SelectOption, Switch};

pub const REPLY_DELAYS: [u64; 4] = [0, 15, 60, 120];
const WAKE_DELAYS: [u64; 4] = [0, 15, 30, 60];
const HANDOFF_LIMITS: [u64; 3] = [3, 6, 10];
const RETRIES: [u64; 5] = [0, 1, 2, 3, 5];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Decisions,
    Access,
    Pace,
    Stopped,
    Code,
}

impl Section {
    pub const ALL: [Self; 5] = [
        Self::Decisions,
        Self::Access,
        Self::Pace,
        Self::Stopped,
        Self::Code,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Decisions => s::DECISIONS,
            Self::Access => s::ACCESS,
            Self::Pace => s::PACE,
            Self::Stopped => s::STOPPED,
            Self::Code => s::CODE,
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Decisions => IconName::SlidersHorizontal,
            Self::Access => IconName::Shield,
            Self::Pace => IconName::Timer,
            Self::Stopped => IconName::RotateCcw,
            Self::Code => IconName::GitBranch,
        }
    }
}

pub enum PanelEvent {
    /// The settings that changed.
    Changed(Value),
    /// Give every member that follows the team the access shown now.
    ApplyAccess,
}

pub struct ManagerPanel {
    workspace: Entity<Workspace>,
    settings: Value,
    /// One group of the settings, or all of them with the longer ones folded.
    section: Option<Section>,
    /// Members that follow the team's access. A team that is not made yet has no such button.
    following: Option<usize>,
    disabled: bool,
    open: HashSet<&'static str>,
    backup: Choice,
}

impl EventEmitter<PanelEvent> for ManagerPanel {}

/// `plansPolicy`: a team that waits for approval shows as "Ask me first".
pub fn policy(settings: &Value) -> &str {
    if flag(settings, "requireApproval") {
        "ask"
    } else {
        some_text(settings, "decidePolicy").unwrap_or("balanced")
    }
}

pub fn policy_patch(policy: &str) -> Value {
    json!({ "decidePolicy": policy, "requireApproval": policy == "ask" })
}

pub fn delay_label(seconds: u64) -> String {
    match seconds {
        0 => s::RIGHT_AWAY.to_owned(),
        seconds if seconds < 60 => format!("{seconds} sec"),
        seconds => format!("{} min", seconds / 60),
    }
}

impl ManagerPanel {
    pub fn new(
        workspace: Entity<Workspace>,
        settings: Value,
        section: Option<Section>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let backup = Choice::new(true, window, cx, |this: &mut Self, picked, _, cx| {
            this.add_backup(picked, cx);
        });
        Self {
            workspace,
            settings,
            section,
            following: None,
            disabled: false,
            open: HashSet::new(),
            backup,
        }
    }

    pub fn follow(&mut self, settings: &Value, section: Option<Section>) {
        self.settings.clone_from(settings);
        self.section = section;
    }

    pub fn set_members(&mut self, following: usize, disabled: bool) {
        self.following = Some(following);
        self.disabled = disabled;
    }

    fn change(&mut self, patch: Value, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        form::merge(&mut self.settings, &patch);
        cx.emit(PanelEvent::Changed(patch));
        cx.notify();
    }

    fn backups(&self) -> &[Value] {
        list(&self.settings, "backupModels")
    }

    /// Every model that is not a backup yet, by `provider/model`.
    fn backup_choices(&self, cx: &App) -> Vec<(String, String, Value)> {
        let held = self.backups();
        self.workspace
            .read(cx)
            .providers()
            .iter()
            .flat_map(|provider| {
                provider.models.iter().map(move |model| {
                    (
                        format!("{}/{}", provider.id, model.slug),
                        format!("{} · {}", provider.label, model.name),
                        json!({
                            "instanceId": provider.id,
                            "label": provider.label,
                            "model": model.slug,
                        }),
                    )
                })
            })
            .filter(|(_, _, choice)| {
                !held.iter().any(|backup| {
                    backup["instanceId"] == choice["instanceId"]
                        && backup["model"] == choice["model"]
                })
            })
            .collect()
    }

    fn add_backup(&mut self, picked: &str, cx: &mut Context<Self>) {
        let choices = self.backup_choices(cx);
        if let Some((_, _, choice)) = choices.into_iter().find(|(key, _, _)| key == picked) {
            let mut backups = self.backups().to_vec();
            backups.push(choice);
            self.change(json!({ "backupModels": backups }), cx);
        }
    }

    fn changed(&self, keys: &[&str]) -> Option<(SharedString, bool)> {
        let defaults = manager_defaults();
        keys.iter()
            .any(|key| self.settings[*key] != defaults[*key])
            .then(|| (f::CHANGED.into(), false))
    }

    /// `Choices`: one value out of a few.
    fn choices(
        &self,
        key: &'static str,
        label: &'static str,
        options: Vec<(Value, String)>,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let value = &self.settings[key];
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(
                options
                    .into_iter()
                    .enumerate()
                    .map(|(at, (option, words))| {
                        let picked = option == *value
                            || key == "defaultExecutionMode"
                                && value.is_null()
                                && option == json!("supervised");
                        let hover = theme.colors.muted.opacity(0.5);
                        pressable((key, at), theme)
                            .role(Role::RadioButton)
                            .aria_label(format!("{label}: {words}"))
                            .aria_selected(picked)
                            .rounded(theme.sizes.radius_md)
                            .px(px(10.))
                            .py(px(6.))
                            .text_xs()
                            .map(|this| {
                                if picked {
                                    this.border_color(theme.colors.primary.opacity(0.6))
                                        .bg(theme.colors.primary.opacity(0.05))
                                        .font_weight(FontWeight::MEDIUM)
                                } else {
                                    this.border_color(theme.colors.border)
                                        .text_color(theme.colors.muted_foreground)
                                        .hover(move |style| style.bg(hover))
                                }
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change(json!({ key: option }), cx);
                            }))
                            .child(words)
                    }),
            )
    }

    fn numbers(
        &self,
        key: &'static str,
        label: &'static str,
        options: &[u64],
        words: fn(u64) -> String,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let options = options.iter().map(|at| (json!(at), words(*at))).collect();
        self.choices(key, label, options, theme, cx)
    }

    fn toggle(
        &self,
        key: &'static str,
        title: &'static str,
        hint: &'static str,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(caption(title))
                    .child(muted(hint, theme)),
            )
            .child(
                Switch::new(key)
                    .aria_label(title)
                    .checked(flag(&self.settings, key))
                    .disabled(self.disabled)
                    .on_change(move |on, _, cx| {
                        let on = *on;
                        let _ = this.update(cx, |this, cx| this.change(json!({ key: on }), cx));
                    }),
            )
            .into_any_element()
    }

    /// `DeputyPolicyPicker`
    fn policies(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let shown = policy(&self.settings);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .children(s::POLICIES.map(|(value, label, hint)| {
                let picked = shown == value;
                let hover = theme.colors.muted.opacity(0.5);
                pressable(value, theme)
                    .aria_label(label)
                    .aria_selected(picked)
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .rounded(theme.sizes.radius_lg)
                    .px_3()
                    .py(px(10.))
                    .map(|this| {
                        if picked {
                            this.border_color(theme.colors.primary.opacity(0.6))
                                .bg(theme.colors.primary.opacity(0.05))
                        } else {
                            this.border_color(theme.colors.border)
                                .hover(move |style| style.bg(hover))
                        }
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.change(policy_patch(value), cx);
                    }))
                    .child(radio(picked, theme))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(caption(label))
                            .child(muted(hint, theme).mt(px(2.))),
                    )
            }))
    }

    fn backup_list(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let choices = self.backup_choices(cx);
        let providers = self.workspace.read(cx).providers();
        let rows: Vec<_> = self
            .backups()
            .iter()
            .enumerate()
            .map(|(at, backup)| {
                let (provider, model) = (text(backup, "instanceId"), text(backup, "model"));
                let label = format!(
                    "{} · {}",
                    some_text(backup, "label").unwrap_or(provider),
                    model_label(providers, provider, model)
                );
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.border)
                    .px_2()
                    .py_1()
                    .text_size(theme.typography.text_3xs)
                    .child(
                        div()
                            .text_color(theme.colors.muted_foreground)
                            .child(format!("{}.", at + 1)),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .child(
                        pressable(("backup-remove", at), theme)
                            .aria_label(with(s::REMOVE_BACKUP, "model", model))
                            .text_color(theme.colors.muted_foreground)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut backups = this.backups().to_vec();
                                if at < backups.len() {
                                    backups.remove(at);
                                }
                                this.change(json!({ "backupModels": backups }), cx);
                            }))
                            .child(Icon::new(IconName::X).size_3()),
                    )
            })
            .collect();
        let none = choices.is_empty();
        let options = choices
            .into_iter()
            .map(|(key, label, _)| SelectOption::new(key, label))
            .collect();
        let picker = self.backup.show(options, "", s::ADD_BACKUP, window, cx);
        div()
            .flex()
            .flex_col()
            .gap_1()
            .children(rows)
            .when(!none, |this| {
                this.child(
                    as_model_picker(picker)
                        .accessibility_label(s::ADD_BACKUP)
                        .disabled(self.disabled),
                )
            })
    }

    fn access(&self, theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        let modes = EXECUTION_MODES
            .map(|mode| (json!(mode), mode_label(mode).to_owned()))
            .to_vec();
        let modes = self.choices("defaultExecutionMode", s::DEFAULT_ACCESS, modes, theme, cx);
        let mut parts = vec![field(s::DEFAULT_ACCESS, None, modes, theme).into_any_element()];
        if let (Some(count), Some(mode)) = (
            self.following,
            some_text(&self.settings, "defaultExecutionMode"),
        ) {
            let words = if mode == "autonomous" {
                s::APPLY_FULL
            } else {
                s::APPLY
            };
            parts.push(
                div()
                    .flex()
                    .child(
                        Button::new("team-apply-access")
                            .label(with(words, "count", &count.to_string()))
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(self.disabled || count == 0)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(PanelEvent::ApplyAccess);
                            })),
                    )
                    .into_any_element(),
            );
        }
        parts
    }

    fn pace(&self, theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        let involvement = s::INVOLVEMENT
            .map(|(value, words)| (json!(value), words.to_owned()))
            .to_vec();
        let up_to = |count: u64| with(s::UP_TO, "count", &count.to_string());
        [
            field(
                s::REPLY_AFTER,
                Some(s::REPLY_AFTER_HINT),
                self.numbers(
                    "replyDelaySeconds",
                    s::REPLY_AFTER,
                    &REPLY_DELAYS,
                    delay_label,
                    theme,
                    cx,
                ),
                theme,
            ),
            field(
                s::ROUNDS,
                Some(s::ROUNDS_HINT),
                self.numbers("handoffLimit", s::ROUNDS, &HANDOFF_LIMITS, up_to, theme, cx),
                theme,
            ),
            field(
                s::WAKE_REPLY,
                Some(s::WAKE_REPLY_HINT),
                self.numbers(
                    "managerWakeDelaySeconds",
                    s::WAKE_REPLY,
                    &WAKE_DELAYS,
                    delay_label,
                    theme,
                    cx,
                ),
                theme,
            ),
            field(
                s::WAKE_QUEUE,
                Some(s::WAKE_QUEUE_HINT),
                self.choices("managerInvolvement", s::WAKE_QUEUE, involvement, theme, cx),
                theme,
            ),
        ]
        .map(IntoElement::into_any_element)
        .into()
    }

    fn stopped(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let backups = self.backup_list(theme, window, cx);
        let times = |count: u64| match count {
            0 => s::OFF.to_owned(),
            1 => s::ONCE.to_owned(),
            count => with(s::TIMES, "count", &count.to_string()),
        };
        let retries = self.numbers("retryStopped", s::TELL_CONTINUE, &RETRIES, times, theme, cx);
        vec![
            field(s::TELL_CONTINUE, None, retries, theme).into_any_element(),
            field(s::BACKUP_MODELS, None, backups, theme).into_any_element(),
            self.toggle(
                "takeOverStopped",
                s::TAKE_OVER,
                s::TAKE_OVER_HINT,
                theme,
                cx,
            ),
        ]
    }

    fn code(&self, theme: &Theme, cx: &Context<Self>) -> Vec<AnyElement> {
        [
            ("memberWorktrees", s::OWN_WORKTREE, s::OWN_WORKTREE_HINT),
            ("newSessionPerTask", s::NEW_SESSION, s::NEW_SESSION_HINT),
        ]
        .map(|(key, title, hint)| self.toggle(key, title, hint, theme, cx))
        .into()
    }

    fn fold(&self, id: &'static str, cx: &Context<Self>) -> (bool, Press) {
        let this = cx.weak_entity();
        let toggle = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                if !this.open.remove(id) {
                    this.open.insert(id);
                }
                cx.notify();
            });
        };
        (self.open.contains(id), std::rc::Rc::new(toggle))
    }

    fn built_ins(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        const ID: &str = "manager-always";
        let (open, toggle) = self.fold(ID, cx);
        let hover = theme.colors.muted.opacity(0.4);
        div()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_dashed()
            .border_color(theme.colors.border)
            .child(
                pressable(ID, theme)
                    .aria_expanded(open)
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded(theme.sizes.radius_xl)
                    .px(px(14.))
                    .py(px(10.))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.muted_foreground)
                    .hover(move |style| style.bg(hover))
                    .on_click(move |_, window, cx| toggle(window, cx))
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size_3(),
                    )
                    .child(s::ALWAYS_DOES),
            )
            .when(open, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .px(px(14.))
                        .pb_3()
                        .children(s::BUILT_INS.map(|rule| {
                            div()
                                .flex()
                                .items_start()
                                .gap(px(6.))
                                .text_xs()
                                .child(
                                    Icon::new(IconName::Check)
                                        .size_3()
                                        .mt(px(2.))
                                        .text_color(theme.colors.success_foreground),
                                )
                                .child(div().flex_1().min_w_0().child(rule))
                        })),
                )
            })
    }
}

impl Render for ManagerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let mut parts = Vec::new();
        for section in Section::ALL {
            if self.section.is_some_and(|shown| shown != section) {
                continue;
            }
            // The longer groups are folded while all of them stand under each other.
            let id = match section {
                Section::Pace => Some("team-pace"),
                Section::Stopped => Some("team-stopped"),
                _ => None,
            }
            .filter(|_| self.section.is_none());
            let fold = id.map(|id| self.fold(id, cx));
            let shut = fold.as_ref().is_some_and(|(open, _)| !open);
            let (hint, status) = match section {
                Section::Decisions => (s::DECISIONS_HINT, None),
                Section::Access => (s::ACCESS_HINT, None),
                Section::Pace => (
                    s::PACE_HINT,
                    self.changed(&[
                        "replyDelaySeconds",
                        "handoffLimit",
                        "managerWakeDelaySeconds",
                        "managerInvolvement",
                    ]),
                ),
                Section::Stopped => (
                    s::STOPPED_HINT,
                    self.changed(&["retryStopped", "backupModels", "takeOverStopped"]),
                ),
                Section::Code => (s::CODE_HINT, None),
            };
            let content = match section {
                _ if shut => Vec::new(),
                Section::Decisions => {
                    let policies = self.policies(&theme, cx);
                    vec![field(s::DECIDES, None, policies, &theme).into_any_element()]
                }
                Section::Access => self.access(&theme, cx),
                Section::Pace => self.pace(&theme, cx),
                Section::Stopped => self.stopped(&theme, window, cx),
                Section::Code => self.code(&theme, cx),
            };
            let group = Group {
                id: id.unwrap_or_default(),
                title: section.label(),
                hint: Some(hint),
                status,
                fold,
            };
            parts.push(group.show(content, &theme).into_any_element());
        }
        if matches!(self.section, None | Some(Section::Decisions)) {
            parts.push(self.built_ins(&theme, cx).into_any_element());
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(self.disabled, |this| this.opacity(0.6))
            .children(parts)
    }
}

fn field(label: &'static str, hint: Option<&'static str>, control: Div, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(caption(label))
        .when_some(hint, |this, hint| this.child(muted(hint, theme)))
        .child(control)
}

fn muted(words: &'static str, theme: &Theme) -> Div {
    div()
        .text_xs()
        .line_height(relative(1.625))
        .text_color(theme.colors.muted_foreground)
        .child(words)
}

/// The mark in front of one of several choices.
fn radio(picked: bool, theme: &Theme) -> Div {
    div()
        .mt(px(2.))
        .flex_none()
        .size_4()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(if picked {
            theme.colors.primary
        } else {
            theme.colors.muted_foreground.opacity(0.5)
        })
        .when(picked, |this| {
            this.child(div().size_2().rounded_full().bg(theme.colors.primary))
        })
}
