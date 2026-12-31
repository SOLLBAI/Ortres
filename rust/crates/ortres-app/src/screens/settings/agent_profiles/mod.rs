#![allow(dead_code)]

//! Settings → Agent profiles (S5, #4169), following
//! `apps/web/src/components/settings/AgentProfilesSettings.tsx` and
//! `agentProfilesSettings.logic.ts`.
//!
//! Data comes from `fixture.json` in this folder (no real names, paths or secrets). Colours,
//! sizes and fonts come from `crate::theme::Theme` (F2). Controls follow the F3 `crate::ui`
//! contract; they are private here until F3 lands so the screen stays testable, like F8.
//! Every server mutation and navigation goes through one `AgentProfileAction` callback (F4).

pub mod strings;

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnAction = Arc<dyn Fn(AgentProfileAction) + Send + Sync>;

pub const AGENT_PROFILE_ICON_MAX_LENGTH: usize = 16;
pub const AGENT_PROFILE_NAME_MAX_LENGTH: usize = 64;
pub const AGENT_PROFILE_DESCRIPTION_MAX_LENGTH: usize = 280;
pub const AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH: usize = 16_000;
pub const AGENT_PROFILE_MAX_COUNT: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub enum AgentProfileAction {
    Create {
        environment_id: String,
        fields: AgentProfileFields,
    },
    Update {
        environment_id: String,
        id: String,
        expected_revision: String,
        fields: AgentProfileFields,
    },
    SetArchived {
        environment_id: String,
        id: String,
        archived: bool,
    },
    Delete {
        environment_id: String,
        id: String,
        name: String,
    },
    ConfirmDelete {
        environment_id: String,
        id: String,
        name: String,
    },
    CancelDelete,
    CloseEditor,
    ShowArchived(bool),
    ToggleMenu(String),
    OpenEditor {
        environment_id: String,
        profile_id: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccessState {
    Ready,
    Disconnected,
    Checking,
    Denied(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentProfile {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub description: Option<String>,
    pub instructions: String,
    pub instructions_visible: bool,
    pub instructions_length: u64,
    pub runtime_mode: Option<String>,
    pub interaction_mode: Option<String>,
    pub model_selection: Option<String>,
    pub accent_color: Option<String>,
    pub archived_at: Option<String>,
    pub revision: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentProfileIssue {
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EnvironmentLoad {
    Loading,
    Failed(String),
    Loaded {
        directory: String,
        profiles: Vec<AgentProfile>,
        issues: Vec<AgentProfileIssue>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnvironmentProfiles {
    pub environment_id: String,
    pub label: String,
    pub connected: bool,
    pub can_manage: bool,
    pub load: EnvironmentLoad,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentProfileDraft {
    pub editing: Option<AgentProfile>,
    pub name: String,
    pub icon: String,
    pub description: String,
    pub instructions: String,
    pub runtime_mode: String,
    pub interaction_mode: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentProfileFields {
    pub name: String,
    pub icon: Option<String>,
    pub accent_color: Option<String>,
    pub description: Option<String>,
    pub instructions: String,
    pub model_selection: Option<String>,
    pub runtime_mode: Option<String>,
    pub interaction_mode: Option<String>,
}

pub const EMPTY_AGENT_PROFILE_DRAFT: AgentProfileDraft = AgentProfileDraft {
    editing: None,
    name: String::new(),
    icon: String::new(),
    description: String::new(),
    instructions: String::new(),
    runtime_mode: String::new(),
    interaction_mode: String::new(),
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentProfileDraftProblem {
    NameRequired,
    InstructionsTooLong,
}

pub fn profile_to_draft(profile: &AgentProfile) -> AgentProfileDraft {
    AgentProfileDraft {
        editing: Some(profile.clone()),
        name: profile.name.clone(),
        icon: profile.icon.clone().unwrap_or_default(),
        description: profile.description.clone().unwrap_or_default(),
        instructions: profile.instructions.clone(),
        runtime_mode: profile.runtime_mode.clone().unwrap_or_default(),
        interaction_mode: profile.interaction_mode.clone().unwrap_or_default(),
    }
}

pub fn agent_profile_draft_problem(draft: &AgentProfileDraft) -> Option<AgentProfileDraftProblem> {
    if draft.name.trim().is_empty() {
        return Some(AgentProfileDraftProblem::NameRequired);
    }
    if draft.instructions.encode_utf16().count() > AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH {
        return Some(AgentProfileDraftProblem::InstructionsTooLong);
    }
    None
}

fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for character in text.chars() {
        let size = character.len_utf16();
        if units + size > max_units {
            break;
        }
        units += size;
        out.push(character);
    }
    out
}

pub fn draft_to_fields(draft: &AgentProfileDraft) -> AgentProfileFields {
    let icon = draft.icon.trim();
    let description = draft.description.trim();
    AgentProfileFields {
        name: truncate_utf16(draft.name.trim(), AGENT_PROFILE_NAME_MAX_LENGTH),
        icon: if icon.is_empty() {
            None
        } else {
            Some(truncate_utf16(icon, AGENT_PROFILE_ICON_MAX_LENGTH))
        },
        accent_color: draft
            .editing
            .as_ref()
            .and_then(|profile| profile.accent_color.clone()),
        description: if description.is_empty() {
            None
        } else {
            Some(truncate_utf16(
                description,
                AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
            ))
        },
        instructions: draft.instructions.clone(),
        model_selection: draft
            .editing
            .as_ref()
            .and_then(|profile| profile.model_selection.clone()),
        runtime_mode: if draft.runtime_mode.is_empty() {
            None
        } else {
            Some(draft.runtime_mode.clone())
        },
        interaction_mode: if draft.interaction_mode.is_empty() {
            None
        } else {
            Some(draft.interaction_mode.clone())
        },
    }
}

fn profile_name_cmp(left: &AgentProfile, right: &AgentProfile) -> std::cmp::Ordering {
    left.name
        .to_lowercase()
        .cmp(&right.name.to_lowercase())
        .then_with(|| left.id.cmp(&right.id))
}

/// `splitAgentProfiles` from `agentProfilesSettings.logic.ts`.
pub fn split_agent_profiles(profiles: &[AgentProfile]) -> (Vec<AgentProfile>, Vec<AgentProfile>) {
    let mut active: Vec<AgentProfile> = profiles
        .iter()
        .filter(|profile| profile.archived_at.is_none())
        .cloned()
        .collect();
    let mut archived: Vec<AgentProfile> = profiles
        .iter()
        .filter(|profile| profile.archived_at.is_some())
        .cloned()
        .collect();
    active.sort_by(profile_name_cmp);
    archived.sort_by(profile_name_cmp);
    (active, archived)
}

pub fn issue_reason_label(reason: &str) -> &'static str {
    match reason {
        "unreadable" => copy::ISSUE_UNREADABLE,
        "too-large" => copy::ISSUE_TOO_LARGE,
        "invalid" => copy::ISSUE_INVALID,
        "retired-id" => copy::ISSUE_RETIRED_ID,
        _ => copy::ISSUE_INVALID,
    }
}

pub fn runtime_mode_label(mode: &str) -> &'static str {
    match mode {
        "approval-required" => copy::RUNTIME_SUPERVISED,
        "auto-accept-edits" => copy::RUNTIME_AUTO_ACCEPT_EDITS,
        "auto" => copy::RUNTIME_AUTO,
        "full-access" => copy::RUNTIME_FULL_ACCESS,
        _ => copy::DEFAULT_INTERACTION,
    }
}

pub fn interaction_mode_label(mode: &str) -> &'static str {
    match mode {
        "plan" => copy::PLAN_INTERACTION,
        _ => copy::DEFAULT_INTERACTION,
    }
}

/// `runtimeModeOptions` from `runtimeModeConfig.ts`.
pub const RUNTIME_MODE_OPTIONS: [&str; 4] = [
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
pub const INTERACTION_MODE_OPTIONS: [&str; 2] = ["default", "plan"];

#[derive(Clone, Debug, PartialEq)]
pub struct AgentProfilesModel {
    pub access: AccessState,
    pub environments: Vec<EnvironmentProfiles>,
    pub editor: Option<DraftLocation>,
    pub draft: AgentProfileDraft,
    pub saving: bool,
    pub editor_error: Option<String>,
    pub busy: HashSet<String>,
    pub archived_open: HashSet<String>,
    pub menus_open: Option<String>,
    pub confirm_delete: Option<DeleteTarget>,
    pub toast_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftLocation {
    pub environment_id: String,
    pub profile_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteTarget {
    pub environment_id: String,
    pub id: String,
    pub name: String,
    pub issue: bool,
}

impl AgentProfilesModel {
    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or_else(|_| json!({})),
        )
    }

    pub fn from_fixture(value: &Value) -> Self {
        let access = match value.get("access").and_then(Value::as_str) {
            Some("disconnected") => AccessState::Disconnected,
            Some("checking") => AccessState::Checking,
            Some("denied") => AccessState::Denied(
                value
                    .get("accessError")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ),
            _ => AccessState::Ready,
        };
        let environments = value
            .get("environments")
            .and_then(Value::as_array)
            .map(|items| parse_environments(items))
            .unwrap_or_default();
        Self {
            access,
            environments,
            editor: None,
            draft: EMPTY_AGENT_PROFILE_DRAFT,
            saving: false,
            editor_error: None,
            busy: HashSet::new(),
            archived_open: HashSet::new(),
            menus_open: None,
            confirm_delete: None,
            toast_error: None,
        }
    }

    pub fn loading() -> Self {
        let mut model = Self::recorded();
        for environment in &mut model.environments {
            environment.load = EnvironmentLoad::Loading;
        }
        model
    }

    pub fn failed(message: &str) -> Self {
        let mut model = Self::recorded();
        for environment in &mut model.environments {
            environment.load = EnvironmentLoad::Failed(message.to_owned());
        }
        model
    }

    pub fn no_environments() -> Self {
        let mut model = Self::recorded();
        model.environments.clear();
        model
    }

    pub fn can_create(&self) -> bool {
        self.access == AccessState::Ready
            && self
                .environments
                .iter()
                .find(|environment| environment.connected)
                .is_some_and(|environment| environment.can_manage)
    }

    pub fn open_editor(
        &mut self,
        environment_id: &str,
        profile: Option<&AgentProfile>,
        on_action: &OnAction,
    ) {
        if self.access != AccessState::Ready {
            return;
        }
        let Some(environment) = self
            .environments
            .iter()
            .find(|environment| environment.environment_id == environment_id)
        else {
            return;
        };
        if !environment.connected || !environment.can_manage {
            return;
        }
        self.draft = profile
            .map(profile_to_draft)
            .unwrap_or_else(|| EMPTY_AGENT_PROFILE_DRAFT.clone());
        self.editor = Some(DraftLocation {
            environment_id: environment_id.to_owned(),
            profile_id: profile.map(|profile| profile.id.clone()),
        });
        self.editor_error = None;
        self.menus_open = None;
        on_action(AgentProfileAction::OpenEditor {
            environment_id: environment_id.to_owned(),
            profile_id: profile.map(|profile| profile.id.clone()),
        });
    }

    pub fn close_editor(&mut self, on_action: &OnAction) {
        if self.saving {
            return;
        }
        self.editor = None;
        self.editor_error = None;
        on_action(AgentProfileAction::CloseEditor);
    }

    pub fn patch_draft(&mut self, change: impl FnOnce(&mut AgentProfileDraft)) {
        change(&mut self.draft);
    }

    pub fn submit(&mut self, on_action: &OnAction) {
        if self.saving || agent_profile_draft_problem(&self.draft).is_some() {
            return;
        }
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let environment = self
            .environments
            .iter()
            .find(|environment| environment.environment_id == editor.environment_id);
        if !environment.is_some_and(|environment| environment.connected && environment.can_manage) {
            return;
        }
        let fields = draft_to_fields(&self.draft);
        self.saving = true;
        self.editor_error = None;
        if let Some(profile) = &self.draft.editing {
            on_action(AgentProfileAction::Update {
                environment_id: editor.environment_id.clone(),
                id: profile.id.clone(),
                expected_revision: profile.revision.clone(),
                fields,
            });
        } else {
            on_action(AgentProfileAction::Create {
                environment_id: editor.environment_id,
                fields,
            });
        }
    }

    pub fn set_saving(&mut self, saving: bool) {
        self.saving = saving;
    }

    pub fn finish_save(&mut self, result: Result<(), String>) {
        self.saving = false;
        match result {
            Ok(()) => {
                self.editor = None;
                self.editor_error = None;
            }
            Err(message) => self.editor_error = Some(message),
        }
    }

    pub fn action_busy(&self, id: &str) -> bool {
        self.busy.contains(id)
    }

    pub fn set_archived(
        &mut self,
        environment_id: &str,
        profile: &AgentProfile,
        archived: bool,
        on_action: &OnAction,
    ) {
        if self.action_busy(&profile.id) || self.access != AccessState::Ready {
            return;
        }
        if !self.can_manage(environment_id) {
            return;
        }
        self.busy.insert(profile.id.clone());
        on_action(AgentProfileAction::SetArchived {
            environment_id: environment_id.to_owned(),
            id: profile.id.clone(),
            archived,
        });
    }

    pub fn request_delete(
        &mut self,
        environment_id: &str,
        id: &str,
        name: &str,
        issue: bool,
        on_action: &OnAction,
    ) {
        if self.action_busy(id)
            || self.access != AccessState::Ready
            || !self.can_manage(environment_id)
        {
            return;
        }
        self.confirm_delete = Some(DeleteTarget {
            environment_id: environment_id.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            issue,
        });
        on_action(AgentProfileAction::ConfirmDelete {
            environment_id: environment_id.to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
        });
    }

    pub fn confirm_delete(&mut self, on_action: &OnAction) {
        let Some(target) = self.confirm_delete.take() else {
            return;
        };
        self.busy.insert(target.id.clone());
        on_action(AgentProfileAction::Delete {
            environment_id: target.environment_id,
            id: target.id,
            name: target.name,
        });
    }

    pub fn cancel_delete(&mut self, on_action: &OnAction) {
        self.confirm_delete = None;
        on_action(AgentProfileAction::CancelDelete);
    }

    pub fn toggle_archived(&mut self, environment_id: &str, open: bool, on_action: &OnAction) {
        if open {
            self.archived_open.insert(environment_id.to_owned());
        } else {
            self.archived_open.remove(environment_id);
        }
        on_action(AgentProfileAction::ShowArchived(open));
    }

    pub fn toggle_menu(&mut self, key: String, on_action: &OnAction) {
        if self.menus_open.as_deref() == Some(key.as_str()) {
            self.menus_open = None;
        } else {
            self.menus_open = Some(key.clone());
        }
        on_action(AgentProfileAction::ToggleMenu(key));
    }

    pub fn can_manage(&self, environment_id: &str) -> bool {
        self.environments.iter().any(|environment| {
            environment.environment_id == environment_id
                && environment.connected
                && environment.can_manage
        })
    }

    pub fn set_error(&mut self, message: String) {
        self.toast_error = Some(message);
    }

    pub fn clear_archive_result(&mut self, id: &str) {
        self.busy.remove(id);
    }
}

fn parse_environments(items: &[Value]) -> Vec<EnvironmentProfiles> {
    items
        .iter()
        .map(|item| {
            let environment_id = item
                .get("environmentId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let connected = item
                .get("connected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let load = match item.get("state").and_then(Value::as_str) {
                Some("loading") => EnvironmentLoad::Loading,
                Some("failed") => EnvironmentLoad::Failed(
                    item.get("error")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                ),
                _ if !connected => EnvironmentLoad::Loading,
                _ => EnvironmentLoad::Loaded {
                    directory: item
                        .get("directory")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    profiles: item
                        .get("profiles")
                        .and_then(Value::as_array)
                        .map(|profiles| profiles.iter().map(parse_profile).collect())
                        .unwrap_or_default(),
                    issues: item
                        .get("issues")
                        .and_then(Value::as_array)
                        .map(|issues| {
                            issues
                                .iter()
                                .map(|issue| AgentProfileIssue {
                                    id: issue
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned(),
                                    reason: issue
                                        .get("reason")
                                        .and_then(Value::as_str)
                                        .unwrap_or("invalid")
                                        .to_owned(),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                },
            };
            EnvironmentProfiles {
                environment_id,
                label: item
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                connected,
                can_manage: item
                    .get("canManage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                load,
            }
        })
        .collect()
}

fn parse_profile(profile: &Value) -> AgentProfile {
    AgentProfile {
        id: profile
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        name: profile
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        icon: profile
            .get("icon")
            .and_then(Value::as_str)
            .map(str::to_owned),
        description: profile
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned),
        instructions: profile
            .get("instructions")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        instructions_visible: profile
            .get("instructionsVisible")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        instructions_length: profile
            .get("instructionsLength")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        runtime_mode: profile
            .get("runtimeMode")
            .and_then(Value::as_str)
            .map(str::to_owned),
        interaction_mode: profile
            .get("interactionMode")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model_selection: profile
            .get("modelSelection")
            .and_then(|selection| selection.get("model"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        accent_color: profile
            .get("accentColor")
            .and_then(Value::as_str)
            .map(str::to_owned),
        archived_at: profile
            .get("archivedAt")
            .and_then(Value::as_str)
            .map(str::to_owned),
        revision: profile
            .get("revision")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    }
}

pub struct AgentProfilesScreen {
    theme: Theme,
    model: AgentProfilesModel,
    on_action: OnAction,
}

impl AgentProfilesScreen {
    pub fn new(theme: Theme, model: AgentProfilesModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
        }
    }

    pub fn model(&self) -> &AgentProfilesModel {
        &self.model
    }

    fn emit(&self, action: AgentProfileAction) {
        (self.on_action)(action);
    }

    fn button(
        &self,
        id: &str,
        label: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id.to_owned()))
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.secondary)
            .text_color(theme.colors.secondary_foreground)
            .text_size(theme.typography.text_2xs)
            .cursor_pointer()
            .child(label.to_owned())
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                }),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        theme: &Theme,
        title: String,
        description: Option<String>,
        status: Option<String>,
        control: AnyElement,
    ) -> AnyElement {
        let mut content = div().flex().flex_col().gap_1().child(div().child(title));
        if let Some(description) = description {
            content = content.child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(description),
            );
        }
        if let Some(status) = status {
            content = content.child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(status),
            );
        }
        div()
            .flex()
            .justify_between()
            .items_center()
            .gap_3()
            .py_3()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(content)
            .child(control)
            .into_any_element()
    }

    fn render_environment(
        &self,
        theme: &Theme,
        environment: &EnvironmentProfiles,
        show_title: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut rows: Vec<AnyElement> = Vec::new();
        if !environment.connected {
            let label = environment.label.clone();
            rows.push(self.render_row(
                theme,
                copy::ENVIRONMENT_DISCONNECTED.to_owned(),
                Some(copy::RECONNECT_LABEL.replace("{label}", &label)),
                None,
                div().into_any_element(),
            ));
        } else {
            match &environment.load {
                EnvironmentLoad::Loading => rows.push(self.render_row(
                    theme,
                    copy::LOADING.to_owned(),
                    None,
                    None,
                    div().into_any_element(),
                )),
                EnvironmentLoad::Failed(error) => rows.push(self.render_row(
                    theme,
                    copy::COULD_NOT_LOAD.to_owned(),
                    Some(error.clone()),
                    None,
                    div().into_any_element(),
                )),
                EnvironmentLoad::Loaded {
                    directory,
                    profiles,
                    issues,
                } => {
                    let (active, archived) = split_agent_profiles(profiles);
                    if profiles.is_empty() {
                        let mut empty = div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .py_6()
                            .child(copy::NO_PROFILES)
                            .child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(theme.colors.muted_foreground)
                                    .child(copy::NO_PROFILES_DESCRIPTION),
                            );
                        if environment.can_manage && environment.connected {
                            empty = empty.child(self.button(
                                &format!("new-profile-empty-{}", environment.environment_id),
                                copy::NEW_PROFILE,
                                theme,
                                cx,
                                {
                                    let environment_id = environment.environment_id.clone();
                                    move |this, cx| {
                                        this.model.open_editor(
                                            &environment_id,
                                            None,
                                            &this.on_action,
                                        );
                                        cx.notify();
                                    }
                                },
                            ));
                        }
                        rows.push(empty.into_any_element());
                    }
                    for profile in &active {
                        rows.push(self.render_profile_row(theme, environment, profile, cx));
                    }
                    if !archived.is_empty() {
                        let open = self
                            .model
                            .archived_open
                            .contains(&environment.environment_id);
                        let environment_id = environment.environment_id.clone();
                        rows.push(
                            div()
                                .id(SharedString::from(format!(
                                    "archived-toggle-{}",
                                    environment.environment_id
                                )))
                                .cursor_pointer()
                                .py_2()
                                .text_size(theme.typography.text_2xs)
                                .text_color(theme.colors.muted_foreground)
                                .child(
                                    copy::ARCHIVED_COUNT
                                        .replace("{count}", &archived.len().to_string()),
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _: &mut Window, cx| {
                                        this.model.toggle_archived(
                                            &environment_id,
                                            !open,
                                            &this.on_action,
                                        );
                                        cx.notify();
                                    },
                                ))
                                .into_any_element(),
                        );
                        if open {
                            for profile in &archived {
                                rows.push(self.render_profile_row(theme, environment, profile, cx));
                            }
                        }
                    }
                    for issue in issues {
                        let control = if environment.can_manage && environment.connected {
                            self.button(
                                &format!(
                                    "delete-issue-{}-{}",
                                    environment.environment_id, issue.id
                                ),
                                copy::DELETE,
                                theme,
                                cx,
                                {
                                    let environment_id = environment.environment_id.clone();
                                    let id = issue.id.clone();
                                    move |this, cx| {
                                        this.model.request_delete(
                                            &environment_id,
                                            &id,
                                            &id,
                                            true,
                                            &this.on_action,
                                        );
                                        cx.notify();
                                    }
                                },
                            )
                        } else {
                            div().into_any_element()
                        };
                        rows.push(self.render_row(
                            theme,
                            issue.id.clone(),
                            Some(issue_reason_label(&issue.reason).to_owned()),
                            None,
                            control,
                        ));
                    }
                    let file_count = profiles.len() + issues.len();
                    rows.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .py_2()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(copy::STORED_AS_FILES.replace("{directory}", directory))
                            .child(
                                copy::FILES_USED
                                    .replace("{count}", &file_count.to_string())
                                    .replace("{max}", &AGENT_PROFILE_MAX_COUNT.to_string()),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let mut header = div().flex().flex_col().gap_1();
        if show_title {
            header = header.child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(environment.label.clone()),
            );
        }
        header
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(theme.sizes.radius_xl)
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.card)
                    .px_4()
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_profile_row(
        &self,
        theme: &Theme,
        environment: &EnvironmentProfiles,
        profile: &AgentProfile,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let archived = profile.archived_at.is_some();
        let mut title = profile.name.clone();
        if archived {
            title = format!("{title} · {}", copy::ARCHIVED);
        }
        let status = match (&profile.model_selection, profile.instructions_visible) {
            (Some(model), false) => Some(format!("{model} · {}", copy::INSTRUCTIONS_HIDDEN)),
            (Some(model), true) => Some(model.clone()),
            (None, false) => Some(copy::INSTRUCTIONS_HIDDEN.to_owned()),
            (None, true) => None,
        };
        let can_manage = environment.can_manage && environment.connected;
        let key = format!("{}:{}", environment.environment_id, profile.id);
        let menu_open = self.model.menus_open.as_deref() == Some(key.as_str());
        let mut control = div().flex().items_center().gap_1();
        if can_manage {
            let menu_key = key.clone();
            control = control.child(self.button(
                &format!("menu-{}", profile.id),
                copy::ACTIONS_FOR.replace("{name}", &profile.name).as_str(),
                theme,
                cx,
                move |this, cx| {
                    this.model.toggle_menu(menu_key.clone(), &this.on_action);
                    cx.notify();
                },
            ));
            if menu_open {
                let profile_for_edit = profile.clone();
                let environment_id = environment.environment_id.clone();
                let profile_id = profile.id.clone();
                control = control.child(self.button(
                    &format!("edit-{}", profile.id),
                    copy::EDIT,
                    theme,
                    cx,
                    move |this, cx| {
                        if !profile_for_edit.instructions_visible {
                            return;
                        }
                        this.model.open_editor(
                            &environment_id,
                            Some(&profile_for_edit),
                            &this.on_action,
                        );
                        cx.notify();
                    },
                ));
                let environment_id = environment.environment_id.clone();
                let profile_for_archive = profile.clone();
                control = control.child(self.button(
                    &format!("archive-{}", profile.id),
                    if archived {
                        copy::RESTORE
                    } else {
                        copy::ARCHIVE
                    },
                    theme,
                    cx,
                    move |this, cx| {
                        this.model.set_archived(
                            &environment_id,
                            &profile_for_archive,
                            !archived,
                            &this.on_action,
                        );
                        cx.notify();
                    },
                ));
                if archived {
                    let environment_id = environment.environment_id.clone();
                    let id = profile.id.clone();
                    let name = profile.name.clone();
                    control = control.child(self.button(
                        &format!("delete-{}", profile.id),
                        copy::DELETE,
                        theme,
                        cx,
                        move |this, cx| {
                            this.model.request_delete(
                                &environment_id,
                                &id,
                                &name,
                                false,
                                &this.on_action,
                            );
                            cx.notify();
                        },
                    ));
                }
            }
        }
        self.render_row(
            theme,
            title,
            profile.description.clone(),
            status,
            control.into_any_element(),
        )
    }

    fn render_editor(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let draft = &self.model.draft;
        let problem = agent_profile_draft_problem(draft);
        let mut fields: Vec<AnyElement> = Vec::new();
        if let Some(error) = &self.model.editor_error {
            fields.push(
                div()
                    .text_color(theme.colors.destructive)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        fields.push(self.text_field(
            theme,
            copy::ICON,
            if draft.icon.is_empty() {
                "🤖"
            } else {
                draft.icon.as_str()
            },
        ));
        fields.push(self.text_field(
            theme,
            copy::NAME,
            if draft.name.is_empty() {
                copy::NAME_PLACEHOLDER
            } else {
                draft.name.as_str()
            },
        ));
        fields.push(self.text_field(
            theme,
            copy::DESCRIPTION,
            if draft.description.is_empty() {
                copy::DESCRIPTION
            } else {
                draft.description.as_str()
            },
        ));
        fields.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(copy::INSTRUCTIONS)
                        .child(format!(
                            "{} / {}",
                            draft.instructions.encode_utf16().count(),
                            AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH
                        )),
                )
                .child(
                    div()
                        .p_2()
                        .rounded(theme.sizes.radius_sm)
                        .border_1()
                        .border_color(
                            if problem == Some(AgentProfileDraftProblem::InstructionsTooLong) {
                                theme.colors.destructive
                            } else {
                                theme.colors.border
                            },
                        )
                        .child(if draft.instructions.is_empty() {
                            copy::INSTRUCTIONS_PLACEHOLDER.to_owned()
                        } else {
                            draft.instructions.clone()
                        }),
                )
                .into_any_element(),
        );
        fields.push(
            div()
                .flex()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(copy::RUNTIME_MODE)
                        .child(if draft.runtime_mode.is_empty() {
                            copy::USE_COMPOSER_CHOICE.to_owned()
                        } else {
                            runtime_mode_label(&draft.runtime_mode).to_owned()
                        })
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .children(RUNTIME_MODE_OPTIONS.iter().map(|mode| {
                                    let mode = *mode;
                                    self.button(
                                        &format!("runtime-{mode}"),
                                        runtime_mode_label(mode),
                                        theme,
                                        cx,
                                        move |this, cx| {
                                            this.model.patch_draft(|draft| {
                                                draft.runtime_mode = if draft.runtime_mode == mode {
                                                    String::new()
                                                } else {
                                                    mode.to_owned()
                                                };
                                            });
                                            cx.notify();
                                        },
                                    )
                                })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(copy::INTERACTION_MODE)
                        .child(if draft.interaction_mode.is_empty() {
                            copy::USE_COMPOSER_CHOICE.to_owned()
                        } else {
                            interaction_mode_label(&draft.interaction_mode).to_owned()
                        })
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .children(INTERACTION_MODE_OPTIONS.iter().map(|mode| {
                                    let mode = *mode;
                                    self.button(
                                        &format!("interaction-{mode}"),
                                        interaction_mode_label(mode),
                                        theme,
                                        cx,
                                        move |this, cx| {
                                            this.model.patch_draft(|draft| {
                                                draft.interaction_mode =
                                                    if draft.interaction_mode == mode {
                                                        String::new()
                                                    } else {
                                                        mode.to_owned()
                                                    };
                                            });
                                            cx.notify();
                                        },
                                    )
                                })),
                        ),
                )
                .into_any_element(),
        );
        let can_manage = self
            .model
            .editor
            .as_ref()
            .is_some_and(|editor| self.model.can_manage(&editor.environment_id));
        let save_label = if draft.editing.is_some() {
            copy::SAVE_PROFILE
        } else {
            copy::CREATE_PROFILE
        };
        let save = self.button("profile-save", save_label, theme, cx, |this, cx| {
            this.model.submit(&this.on_action);
            cx.notify();
        });
        let cancel = self.button("profile-cancel", copy::CANCEL, theme, cx, |this, cx| {
            this.model.close_editor(&this.on_action);
            cx.notify();
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .child(if draft.editing.is_some() {
                copy::EDIT_PROFILE
            } else {
                copy::NEW_PROFILE_TITLE
            })
            .child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::EDITOR_DESCRIPTION),
            )
            .children(fields)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(if self.model.saving {
                        copy::LOADING.to_owned()
                    } else {
                        String::new()
                    })
                    .child(div().flex().gap_2().child(cancel).child(
                        if !can_manage || problem.is_some() {
                            div().into_any_element()
                        } else {
                            save
                        },
                    )),
            )
            .into_any_element()
    }

    fn text_field(&self, theme: &Theme, label: &'static str, value: &str) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(label)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded(theme.sizes.radius_sm)
                    .border_1()
                    .border_color(theme.colors.border)
                    .child(value.to_owned()),
            )
            .into_any_element()
    }
}

impl Render for AgentProfilesScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let body_size = theme.typography.interface_size;
        if self.model.access != AccessState::Ready {
            let message = match &self.model.access {
                AccessState::Disconnected => copy::CONNECT_DISCONNECTED.to_owned(),
                AccessState::Checking => copy::CHECKING_ACCESS.to_owned(),
                AccessState::Denied(message) => message.clone(),
                AccessState::Ready => String::new(),
            };
            return div()
                .id("settings-agent-profiles")
                .size_full()
                .bg(theme.colors.background)
                .text_color(theme.colors.foreground)
                .text_size(body_size)
                .p_8()
                .child(
                    div()
                        .text_color(theme.colors.muted_foreground)
                        .child(message),
                );
        }
        let mut content: Vec<AnyElement> = Vec::new();
        let mut header = div()
            .flex()
            .justify_between()
            .items_center()
            .child(div().text_size(px(20.0)).child(copy::AGENT_PROFILES));
        if self.model.can_create() {
            let creation_environment = self
                .model
                .environments
                .iter()
                .find(|environment| environment.connected && environment.can_manage)
                .map(|environment| environment.environment_id.clone());
            header = header.child(self.button(
                "new-profile",
                copy::NEW_PROFILE,
                &theme,
                cx,
                move |this, cx| {
                    if let Some(environment_id) = &creation_environment {
                        this.model
                            .open_editor(environment_id, None, &this.on_action);
                        cx.notify();
                    }
                },
            ));
        }
        content.push(header.into_any_element());
        if self.model.environments.is_empty() {
            content.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .py_6()
                    .child(copy::NO_ENVIRONMENTS)
                    .child(
                        div()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(copy::CONNECT_ENVIRONMENT),
                    )
                    .into_any_element(),
            );
        } else {
            content.push(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::INSTRUCTIONS_NOTE)
                    .into_any_element(),
            );
            let show_title = self.model.environments.len() > 1;
            let environments = self.model.environments.clone();
            for environment in &environments {
                content.push(self.render_environment(&theme, environment, show_title, cx));
            }
        }
        if let Some(confirm) = &self.model.confirm_delete {
            let title = if confirm.issue {
                copy::DELETE_CONFIRM.replace("{name}", &confirm.name)
            } else {
                format!(
                    "{} {}",
                    copy::DELETE_CONFIRM.replace("{name}", &confirm.name),
                    copy::DELETE_IRREVERSIBLE
                )
            };
            content.push(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.destructive)
                    .child(title)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(self.button(
                                "delete-cancel",
                                copy::CANCEL,
                                &theme,
                                cx,
                                |this, cx| {
                                    this.model.cancel_delete(&this.on_action);
                                    cx.notify();
                                },
                            ))
                            .child(self.button(
                                "delete-confirm",
                                copy::DELETE,
                                &theme,
                                cx,
                                |this, cx| {
                                    this.model.confirm_delete(&this.on_action);
                                    cx.notify();
                                },
                            )),
                    )
                    .into_any_element(),
            );
        }
        if self.model.editor.is_some() {
            content.push(self.render_editor(&theme, cx));
        }
        if let Some(error) = &self.model.toast_error {
            content.push(
                div()
                    .text_color(theme.colors.destructive)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        div()
            .id("settings-agent-profiles")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(body_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: AgentProfilesModel,
    on_action: OnAction,
) -> Task<Result<(AnyWindowHandle, Entity<AgentProfilesScreen>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(820.0)),
        })),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        cx.new(move |_| AgentProfilesScreen::new(theme, model, on_action))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S5";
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
