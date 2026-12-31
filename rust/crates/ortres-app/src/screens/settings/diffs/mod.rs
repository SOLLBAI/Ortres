//! Settings → Diffs and Worktrees (S13, #4177): diff layout/whitespace/file state, worktree
//! creation/branch naming and t3.json worktree layout approvals from `DiffsSettingsPanel`,
//! `WorktreesSettings.tsx`, `BranchNamingSettings.tsx` and `ProjectWorktreeLayoutSettings.tsx`.

pub mod strings;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, SettingResetButton,
    SettingsPageContainer, SettingsRow, SettingsSection, Switch,
};

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutCommand {
    pub kind: String,
    pub command: String,
    pub approved: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffsModel {
    pub state: LoadState,
    pub can_write: bool,
    pub can_write_all: bool,
    pub can_approve_layout: bool,
    pub is_project_scope: bool,
    pub diff_layout: String,
    pub diff_ignore_whitespace: bool,
    pub diff_files_collapsed: bool,
    pub new_worktrees_start_from_origin: bool,
    pub branch_naming_mode: String,
    pub branch_name_prefix: String,
    pub branch_name_instructions: String,
    pub worktrees_directory: Option<String>,
    pub worktree_submodules: bool,
    pub layout_commands: Vec<LayoutCommand>,
    pub layout_loading: bool,
    pub layout_failed: bool,
    pub policy_denial: Option<String>,
    pub saving_kind: Option<String>,
}

impl Default for DiffsModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            can_write_all: true,
            can_approve_layout: true,
            is_project_scope: false,
            diff_layout: "stacked".to_owned(),
            diff_ignore_whitespace: true,
            diff_files_collapsed: true,
            new_worktrees_start_from_origin: true,
            branch_naming_mode: "static".to_owned(),
            branch_name_prefix: "ortres".to_owned(),
            branch_name_instructions: String::new(),
            worktrees_directory: Some("~/.ortres/worktrees".to_owned()),
            worktree_submodules: false,
            layout_commands: Vec::new(),
            layout_loading: false,
            layout_failed: false,
            policy_denial: None,
            saving_kind: None,
        }
    }
}

impl DiffsModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let flag = |value: &Value, key: &str, fallback: bool| {
            value.get(key).and_then(Value::as_bool).unwrap_or(fallback)
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canWriteAll").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let layout = text(&settings, "diffLayout");
        let branch_naming = text(&settings, "branchNamingMode");
        let worktrees = text(&settings, "worktreesDir");
        Self {
            state,
            can_write: flag(value, "canWrite", true),
            can_write_all: flag(value, "canWriteAll", true),
            can_approve_layout: flag(value, "canApproveLayout", true),
            is_project_scope: flag(value, "isProjectScope", false),
            diff_layout: if layout == "stacked" {
                layout
            } else {
                "split".to_owned()
            },
            diff_ignore_whitespace: flag(&settings, "diffIgnoreWhitespace", true),
            diff_files_collapsed: flag(&settings, "diffFilesCollapsed", true),
            new_worktrees_start_from_origin: flag(&settings, "newWorktreesStartFromOrigin", true),
            branch_naming_mode: if matches!(
                branch_naming.as_str(),
                "static" | "semantic" | "custom"
            ) {
                branch_naming
            } else {
                "static".to_owned()
            },
            branch_name_prefix: text(&settings, "branchNamePrefix"),
            branch_name_instructions: text(&settings, "branchNameInstructions"),
            worktrees_directory: (!worktrees.is_empty()).then_some(worktrees),
            worktree_submodules: flag(&settings, "worktreeSubmodules", false),
            layout_commands: value
                .get("layoutCommands")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| LayoutCommand {
                            kind: text(item, "kind"),
                            command: text(item, "command"),
                            approved: flag(item, "approved", false),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            policy_denial: value
                .get("policyDenial")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write && self.can_write_all
    }

    pub fn can_approve(&self, command: &LayoutCommand) -> bool {
        self.can_approve_layout
            && !self.layout_loading
            && self.saving_kind.is_none()
            && self.state == LoadState::Ready
            && (command.approved || self.policy_denial.is_none())
    }

    pub fn diff_layout_label(&self) -> &'static str {
        if self.diff_layout == "stacked" {
            copy::STACKED
        } else {
            copy::SPLIT
        }
    }

    pub fn branch_naming_label(&self) -> &'static str {
        match self.branch_naming_mode.as_str() {
            "semantic" => copy::SEMANTIC_PREFIX,
            "custom" => copy::CUSTOM_INSTRUCTIONS,
            _ => copy::STATIC_PREFIX,
        }
    }

    pub fn command_title(kind: &str) -> &'static str {
        if kind == "remove" {
            copy::REMOVE_COMMAND
        } else {
            copy::CREATE_COMMAND
        }
    }

    /// `updateSettings` patch for `branchNamePrefix` trims the value; layouts only accept known modes.
    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        let key = action
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let value = action.get("value").cloned().unwrap_or(Value::Null);
        match key {
            "diffLayout" => {
                let next = value.as_str().unwrap_or_default();
                if next == "stacked" || next == "split" {
                    self.diff_layout = next.to_owned();
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "diffLayout": next } }),
                    );
                }
            }
            "diffIgnoreWhitespace" => {
                if let Some(next) = value.as_bool() {
                    self.diff_ignore_whitespace = next;
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "diffIgnoreWhitespace": next } }),
                    );
                }
            }
            "diffFilesCollapsed" => {
                if let Some(next) = value.as_bool() {
                    self.diff_files_collapsed = next;
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "diffFilesCollapsed": next } }),
                    );
                }
            }
            "newWorktreesStartFromOrigin" => {
                if let Some(next) = value.as_bool() {
                    self.new_worktrees_start_from_origin = next;
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "newWorktreesStartFromOrigin": next } }),
                    );
                }
            }
            "branchNamingMode" => {
                let next = value.as_str().unwrap_or_default();
                if matches!(next, "static" | "semantic" | "custom") {
                    self.branch_naming_mode = next.to_owned();
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "branchNamingMode": next } }),
                    );
                }
            }
            "branchNamePrefix" => {
                let next = value.as_str().unwrap_or_default().trim();
                self.branch_name_prefix = next.to_owned();
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "branchNamePrefix": next } }),
                );
            }
            "branchNameInstructions" => {
                let next = value.as_str().unwrap_or_default().trim();
                self.branch_name_instructions = next.to_owned();
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "branchNameInstructions": next } }),
                );
            }
            "toggleLayoutApproval" => {
                let kind = value.as_str().unwrap_or_default();
                if let Some(index) = self
                    .layout_commands
                    .iter()
                    .position(|command| command.kind == kind)
                {
                    let command = self.layout_commands[index].clone();
                    if !self.can_approve(&command) {
                        return;
                    }
                    self.saving_kind = Some(kind.to_owned());
                    on_mutation(&json!({
                        "type": "approveLayoutCommands",
                        "approvals": [{ "kind": kind, "command": if command.approved { Value::Null } else { json!(command.command) } }]
                    }));
                    self.layout_commands[index].approved = !command.approved;
                    self.saving_kind = None;
                }
            }
            _ => (),
        }
    }

    pub fn reset(&mut self, key: &str, default: Value, on_mutation: &OnMutation) {
        self.mutate(json!({ "key": key, "value": default }), on_mutation);
    }
}

pub struct DiffsScreen {
    theme: Theme,
    model: DiffsModel,
    on_mutation: OnMutation,
}

impl DiffsScreen {
    pub fn new(theme: Theme, model: DiffsModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &DiffsModel {
        &self.model
    }
}

impl DiffsScreen {
    fn mutate(&mut self, key: &'static str, value: Value, cx: &mut Context<Self>) {
        let on_mutation = Arc::clone(&self.on_mutation);
        self.model
            .mutate(json!({ "key": key, "value": value }), &on_mutation);
        cx.notify();
    }

    fn switch(
        &self,
        key: &'static str,
        label: &'static str,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(format!("diffs-{key}"))
            .checked(checked)
            .disabled(!self.model.can_mutate())
            .aria_label(label)
            .on_change(cx.listener(move |this, next: &bool, _: &mut Window, cx| {
                this.mutate(key, json!(next), cx);
            }))
    }

    fn choice(
        &self,
        key: &'static str,
        label: &'static str,
        value: &str,
        options: &[(&'static str, &'static str)],
        cx: &mut Context<Self>,
    ) -> Choice {
        Choice::new(format!("diffs-{key}"), value.to_owned())
            .options(options.iter().copied())
            .disabled(!self.model.can_mutate())
            .aria_label(label)
            .on_pick(
                cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                    let value = match value.as_ref() {
                        "true" => json!(true),
                        "false" => json!(false),
                        text => json!(text),
                    };
                    this.mutate(key, value, cx);
                }),
            )
    }

    /// Adds the reset button when the value is not the default one.
    fn with_reset(
        &self,
        row: SettingsRow,
        key: &'static str,
        label: &'static str,
        current: Value,
        default: Value,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        if current == default || !self.model.can_mutate() {
            return row;
        }
        row.reset_action(
            SettingResetButton::new(format!("diffs-reset-{key}"), label).on_click(cx.listener(
                move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.mutate(key, default.clone(), cx);
                },
            )),
        )
    }

    fn diff_section(&self, defaults: &DiffsModel, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let layout = SettingsRow::new("diff-layout", copy::DIFF_LAYOUT)
            .description(copy::DIFF_LAYOUT_DESCRIPTION)
            .control(self.choice(
                "diffLayout",
                copy::DIFF_LAYOUT,
                &model.diff_layout,
                &[("stacked", copy::STACKED), ("split", copy::SPLIT)],
                cx,
            ));
        let whitespace = SettingsRow::new("diff-whitespace", copy::HIDE_WHITESPACE)
            .description(copy::HIDE_WHITESPACE_DESCRIPTION)
            .control(self.switch(
                "diffIgnoreWhitespace",
                copy::HIDE_WHITESPACE,
                model.diff_ignore_whitespace,
                cx,
            ));
        let files = SettingsRow::new("diff-files", copy::DEFAULT_DIFF_FILE_STATE)
            .description(copy::DEFAULT_DIFF_FILE_STATE_DESCRIPTION)
            .control(self.choice(
                "diffFilesCollapsed",
                copy::DEFAULT_DIFF_FILE_STATE,
                if model.diff_files_collapsed {
                    "true"
                } else {
                    "false"
                },
                &[("true", copy::COLLAPSED), ("false", copy::EXPANDED)],
                cx,
            ));
        SettingsSection::new("diffs", copy::DIFFS)
            .child(self.with_reset(
                layout,
                "diffLayout",
                copy::RESET_DIFF_LAYOUT,
                json!(model.diff_layout),
                json!(defaults.diff_layout),
                cx,
            ))
            .child(self.with_reset(
                whitespace,
                "diffIgnoreWhitespace",
                copy::RESET_DIFF_WHITESPACE,
                json!(model.diff_ignore_whitespace),
                json!(defaults.diff_ignore_whitespace),
                cx,
            ))
            .child(self.with_reset(
                files,
                "diffFilesCollapsed",
                copy::RESET_DEFAULT_DIFF_FILE_STATE,
                json!(model.diff_files_collapsed),
                json!(defaults.diff_files_collapsed),
                cx,
            ))
    }

    fn creation_section(&self, defaults: &DiffsModel, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let row = SettingsRow::new("worktrees-remote", copy::START_FROM_REMOTE)
            .description(copy::START_FROM_REMOTE_DESCRIPTION)
            .control(self.switch(
                "newWorktreesStartFromOrigin",
                copy::START_FROM_REMOTE,
                model.new_worktrees_start_from_origin,
                cx,
            ));
        SettingsSection::new("worktree-creation", copy::CREATION).child(self.with_reset(
            row,
            "newWorktreesStartFromOrigin",
            copy::RESET_START_FROM_REMOTE,
            json!(model.new_worktrees_start_from_origin),
            json!(defaults.new_worktrees_start_from_origin),
            cx,
        ))
    }

    fn branches_section(&self, defaults: &DiffsModel, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let mode = model.branch_naming_mode.as_str();
        let naming = SettingsRow::new("branch-naming", copy::WORKTREE_BRANCH_NAMING)
            .description(if mode == "semantic" {
                copy::SEMANTIC_DESCRIPTION
            } else {
                copy::BRANCH_NAMING_DESCRIPTION
            })
            .control(self.choice(
                "branchNamingMode",
                copy::WORKTREE_BRANCH_NAMING,
                mode,
                &[
                    ("static", copy::STATIC_PREFIX),
                    ("semantic", copy::SEMANTIC_PREFIX),
                    ("custom", copy::CUSTOM_INSTRUCTIONS),
                ],
                cx,
            ));
        let section = SettingsSection::new("branches", copy::BRANCHES).child(self.with_reset(
            naming,
            "branchNamingMode",
            copy::RESET_BRANCH_NAMING,
            json!(model.branch_naming_mode),
            json!(defaults.branch_naming_mode),
            cx,
        ));
        match mode {
            "static" => {
                let prefix = if model.branch_name_prefix.is_empty() {
                    copy::NO_PREFIX.to_owned()
                } else {
                    model.branch_name_prefix.clone()
                };
                let row = SettingsRow::new("branch-prefix", copy::BRANCH_PREFIX)
                    .description(copy::BRANCH_PREFIX_DESCRIPTION)
                    .control(div().text_sm().child(prefix));
                section.child(self.with_reset(
                    row,
                    "branchNamePrefix",
                    copy::RESET_BRANCH_PREFIX,
                    json!(model.branch_name_prefix),
                    json!(defaults.branch_name_prefix),
                    cx,
                ))
            }
            "custom" => {
                let row = SettingsRow::new("branch-instructions", copy::BRANCH_INSTRUCTIONS)
                    .description(copy::BRANCH_INSTRUCTIONS_DESCRIPTION)
                    .status(model.branch_name_instructions.clone());
                section.child(self.with_reset(
                    row,
                    "branchNameInstructions",
                    copy::RESET_BRANCH_INSTRUCTIONS,
                    json!(model.branch_name_instructions),
                    json!(defaults.branch_name_instructions),
                    cx,
                ))
            }
            _ => section,
        }
    }

    fn layout_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let mut section = SettingsSection::new("worktree-layout", copy::WORKTREE_LAYOUT);
        for command in &self.model.layout_commands {
            let (status, variant) = if self.model.policy_denial.is_some() {
                (copy::OFF, BadgeVariant::Secondary)
            } else if command.approved {
                (copy::APPROVED, BadgeVariant::Success)
            } else {
                (copy::NEEDS_APPROVAL, BadgeVariant::Warning)
            };
            let kind = command.kind.clone();
            section = section.child(
                SettingsRow::new(
                    format!("layout-row-{}", command.kind),
                    DiffsModel::command_title(&command.kind),
                )
                .description(command.command.clone())
                .control(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Badge::new(format!("layout-status-{}", command.kind), status)
                                .variant(variant),
                        )
                        .child(
                            Button::new(format!("layout-{}", command.kind))
                                .label(if command.approved {
                                    copy::REVOKE
                                } else {
                                    copy::APPROVE
                                })
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .disabled(!self.model.can_approve(command))
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _: &mut Window, cx| {
                                        this.mutate("toggleLayoutApproval", json!(kind), cx);
                                    },
                                )),
                        ),
                ),
            );
        }
        section
    }
}

impl Render for DiffsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::ERROR),
            LoadState::Disconnected => Some(copy::DISCONNECTED),
            LoadState::NoPermission => Some(copy::NO_PERMISSION),
            LoadState::Ready => None,
        };
        let mut page = SettingsPageContainer::new("settings-diffs-page");
        if let Some(notice) = notice {
            page = page.child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(notice),
            );
        } else {
            let defaults = DiffsModel::default();
            page = page
                .child(self.diff_section(&defaults, cx))
                .child(self.creation_section(&defaults, cx))
                .child(self.branches_section(&defaults, cx));
            if !self.model.layout_commands.is_empty() {
                page = page.child(self.layout_section(cx));
            }
        }
        div()
            .id("settings-diffs")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(page)
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: DiffsModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<DiffsScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| DiffsScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S13";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
