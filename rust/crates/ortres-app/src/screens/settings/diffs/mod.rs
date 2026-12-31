//! Settings → Diffs and Worktrees (S13, #4177): diff layout/whitespace/file state, worktree
//! creation/branch naming and t3.json worktree layout approvals from `DiffsSettingsPanel`,
//! `WorktreesSettings.tsx`, `BranchNamingSettings.tsx` and `ProjectWorktreeLayoutSettings.tsx`.
//! Recorded fixture state, one mutation callback (F4 server settings/filesystem commands), F2
//! theme tokens, private controls per F3 #4145 until F3 lands.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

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
            diff_layout: "split".to_owned(),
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
            _ => return,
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

impl Render for DiffsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let button = |id: String,
                      label: &'static str,
                      action: Value,
                      disabled: bool,
                      cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(enabled && !disabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            let on = Arc::clone(&this.on_mutation);
                            this.model.mutate(action.clone(), &on);
                            cx.notify();
                        },
                    ))
                })
                .child(label)
                .into_any_element()
        };
        let row = |title: String, description: String, control: AnyElement| {
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_4()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().child(title))
                        .when(!description.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(description),
                            )
                        }),
                )
                .child(control)
                .into_any_element()
        };
        let card = |rows: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(rows)
                .into_any_element()
        };
        let content: AnyElement = match self.model.state {
            LoadState::Loading => div()
                .text_color(muted)
                .child(copy::LOADING)
                .into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child(copy::ERROR)
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::DISCONNECTED)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::NO_PERMISSION)
                .into_any_element(),
            LoadState::Ready => {
                let mut sections = Vec::new();
                let diff_rows = vec![
                    row(
                        copy::DIFF_LAYOUT.to_owned(),
                        copy::DIFF_LAYOUT_DESCRIPTION.to_owned(),
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "diffs-layout-stacked".to_owned(),
                                copy::STACKED,
                                json!({ "key": "diffLayout", "value": "stacked" }),
                                false,
                                cx,
                            ))
                            .child(button(
                                "diffs-layout-split".to_owned(),
                                copy::SPLIT,
                                json!({ "key": "diffLayout", "value": "split" }),
                                false,
                                cx,
                            ))
                            .into_any_element(),
                    ),
                    row(
                        copy::HIDE_WHITESPACE.to_owned(),
                        copy::HIDE_WHITESPACE_DESCRIPTION.to_owned(),
                        button(
                            "diffs-whitespace".to_owned(),
                            if self.model.diff_ignore_whitespace {
                                copy::ON
                            } else {
                                copy::OFF
                            },
                            json!({ "key": "diffIgnoreWhitespace", "value": !self.model.diff_ignore_whitespace }),
                            false,
                            cx,
                        ),
                    ),
                    row(
                        copy::DEFAULT_DIFF_FILE_STATE.to_owned(),
                        copy::DEFAULT_DIFF_FILE_STATE_DESCRIPTION.to_owned(),
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "diffs-files-expanded".to_owned(),
                                copy::EXPANDED,
                                json!({ "key": "diffFilesCollapsed", "value": false }),
                                false,
                                cx,
                            ))
                            .child(button(
                                "diffs-files-collapsed".to_owned(),
                                copy::COLLAPSED,
                                json!({ "key": "diffFilesCollapsed", "value": true }),
                                false,
                                cx,
                            ))
                            .into_any_element(),
                    ),
                ];
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child(copy::DIFFS),
                        )
                        .child(card(diff_rows))
                        .into_any_element(),
                );
                let creation_rows = vec![
                    row(
                        copy::START_FROM_REMOTE.to_owned(),
                        copy::START_FROM_REMOTE_DESCRIPTION.to_owned(),
                        button(
                            "worktrees-start-remote".to_owned(),
                            if self.model.new_worktrees_start_from_origin {
                                copy::ON
                            } else {
                                copy::OFF
                            },
                            json!({ "key": "newWorktreesStartFromOrigin", "value": !self.model.new_worktrees_start_from_origin }),
                            false,
                            cx,
                        ),
                    ),
                    row(
                        copy::WORKTREE_BRANCH_NAMING.to_owned(),
                        if self.model.branch_naming_mode == "semantic" {
                            copy::SEMANTIC_DESCRIPTION.to_owned()
                        } else {
                            copy::BRANCH_NAMING_DESCRIPTION.to_owned()
                        },
                        div()
                            .flex()
                            .gap_2()
                            .child(button(
                                "branch-naming-static".to_owned(),
                                copy::STATIC_PREFIX,
                                json!({ "key": "branchNamingMode", "value": "static" }),
                                false,
                                cx,
                            ))
                            .child(button(
                                "branch-naming-semantic".to_owned(),
                                copy::SEMANTIC_PREFIX,
                                json!({ "key": "branchNamingMode", "value": "semantic" }),
                                false,
                                cx,
                            ))
                            .child(button(
                                "branch-naming-custom".to_owned(),
                                copy::CUSTOM_INSTRUCTIONS,
                                json!({ "key": "branchNamingMode", "value": "custom" }),
                                false,
                                cx,
                            ))
                            .into_any_element(),
                    ),
                ];
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child(copy::CREATION),
                        )
                        .child(card(creation_rows))
                        .into_any_element(),
                );
                if self.model.branch_naming_mode == "static" {
                    sections.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(copy::BRANCHES),
                            )
                            .child(card(vec![row(
                                copy::BRANCH_PREFIX.to_owned(),
                                copy::BRANCH_PREFIX_DESCRIPTION.to_owned(),
                                div()
                                    .child(if self.model.branch_name_prefix.is_empty() {
                                        copy::NO_PREFIX.to_owned()
                                    } else {
                                        self.model.branch_name_prefix.clone()
                                    })
                                    .into_any_element(),
                            )]))
                            .into_any_element(),
                    );
                } else if self.model.branch_naming_mode == "custom" {
                    sections.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(copy::BRANCHES),
                            )
                            .child(card(vec![row(
                                copy::BRANCH_INSTRUCTIONS.to_owned(),
                                copy::BRANCH_INSTRUCTIONS_DESCRIPTION.to_owned(),
                                div()
                                    .child(self.model.branch_name_instructions.clone())
                                    .into_any_element(),
                            )]))
                            .into_any_element(),
                    );
                }
                if !self.model.layout_commands.is_empty() {
                    let layout_rows = self
                        .model
                        .layout_commands
                        .iter()
                        .map(|command| {
                            let status = if self.model.policy_denial.is_some() {
                                copy::OFF
                            } else if command.approved {
                                copy::APPROVED
                            } else {
                                copy::NEEDS_APPROVAL
                            };
                            let can_approve = self.model.can_approve(command);
                            row(
                                format!(
                                    "{} · {}",
                                    DiffsModel::command_title(&command.kind),
                                    status
                                ),
                                command.command.clone(),
                                button(
                                    format!("layout-{}", command.kind),
                                    if command.approved {
                                        copy::REVOKE
                                    } else {
                                        copy::APPROVE
                                    },
                                    json!({ "key": "toggleLayoutApproval", "value": command.kind }),
                                    !can_approve,
                                    cx,
                                ),
                            )
                        })
                        .collect();
                    sections.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(copy::WORKTREE_LAYOUT),
                            )
                            .child(card(layout_rows))
                            .into_any_element(),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .children(sections)
                    .into_any_element()
            }
        };
        div()
            .id("settings-diffs")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child(copy::DIFFS))
                    .child(content),
            )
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
