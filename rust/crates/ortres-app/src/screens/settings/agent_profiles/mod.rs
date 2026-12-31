//! Settings → Agent profiles (S5, #4169), following
//! `apps/web/src/components/settings/AgentProfilesSettings.tsx` and
//! `agentProfilesSettings.logic.ts`.
//!
//! The list follows `agentProfiles.subscribe`; each change is one `AgentProfileAction`.
//! `fixture.json` is for tests and pictures.

pub mod strings;
mod view;

pub use view::AgentProfilesScreen;

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{ServerState, holds_scope, ready_config};
use crate::data::{LOCAL_ENVIRONMENT, PROVIDERS_MANAGE};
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
    pub model_selection: Option<Value>,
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
    pub model_selection: Option<Value>,
    pub runtime_mode: Option<String>,
    pub interaction_mode: Option<String>,
}

impl AgentProfileFields {
    /// The input of `agentProfiles.create`; absent fields are left out.
    pub fn to_input(&self) -> Value {
        let mut input = json!({ "name": self.name, "instructions": self.instructions });
        for (key, value) in [
            ("icon", self.icon.clone().map(Value::from)),
            ("accentColor", self.accent_color.clone().map(Value::from)),
            ("description", self.description.clone().map(Value::from)),
            ("modelSelection", self.model_selection.clone()),
            ("runtimeMode", self.runtime_mode.clone().map(Value::from)),
            (
                "interactionMode",
                self.interaction_mode.clone().map(Value::from),
            ),
        ] {
            if let Some(value) = value {
                input[key] = value;
            }
        }
        input
    }
}

/// Whether a field may still hold `text` (`maxLength` counts UTF-16 units).
pub fn fits(text: &str, max_length: usize) -> bool {
    text.encode_utf16().count() <= max_length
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

    /// The active server's profiles; `latest` is what the subscription sent last.
    pub fn from_server(
        state: &ServerState,
        label: &str,
        can_manage: bool,
        latest: Option<&Value>,
        error: Option<String>,
    ) -> Self {
        let connected = *state == ServerState::Ready;
        let mut environment = latest.cloned().unwrap_or_else(|| json!({}));
        environment["environmentId"] = json!(LOCAL_ENVIRONMENT);
        environment["label"] = json!(label);
        environment["connected"] = json!(connected);
        environment["canManage"] = json!(can_manage);
        match (latest, error) {
            (Some(_), _) => environment["state"] = json!("loaded"),
            (None, Some(error)) => {
                environment["state"] = json!("failed");
                environment["error"] = json!(error);
            }
            (None, None) => environment["state"] = json!("loading"),
        }
        Self::from_fixture(&json!({ "environments": [environment] }))
    }

    /// The list and the access as `server` has them; what is open here stays.
    pub fn follow(&mut self, server: Self) -> bool {
        if self.environments == server.environments && self.access == server.access {
            return false;
        }
        self.environments = server.environments;
        self.access = server.access;
        true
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
            .filter(|selection| selection.is_object())
            .cloned(),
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

pub const SCREEN_ID: &str = "S5";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        AgentProfilesScreen::live(theme, cx)
    })
}

/// What the server says about itself for this page, without the profiles.
fn server(cx: &App) -> (ServerState, String, bool) {
    let label = ready_config(cx)
        .and_then(|config| config["environment"]["label"].as_str().map(str::to_owned))
        .unwrap_or_default();
    (
        ServerState::read(cx),
        label,
        holds_scope(PROVIDERS_MANAGE, cx),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
