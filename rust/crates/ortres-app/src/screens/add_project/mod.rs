//! Add project screen, following `AddProjectDialog.tsx`, `AddProjectToMachineDialog.tsx`,
//! `CommandPaletteAddProject.tsx`, `ProjectCloneToastCoordinator.tsx` and `clone_url.rs`.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, Skeleton, SkeletonShape,
};

pub use strings as copy;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ActionOutcome {
    Success,
    Failure(String),
    Interrupted,
}

pub type OnProjectCommand = Arc<dyn Fn(&ProjectCommand) -> ActionOutcome + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum ProjectCommand {
    AddProject {
        environment_id: String,
        path: String,
    },
    CreateProject {
        environment_id: String,
        root: String,
        name: String,
    },
    CloneProject {
        environment_id: String,
        url: String,
        protocol: String,
        directory: String,
    },
    CancelClone {
        clone_id: String,
    },
    RetryClone {
        clone_id: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloneProtocol {
    Https,
    Ssh,
    Http,
    Git,
}

impl CloneProtocol {
    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value.to_ascii_lowercase().as_str() {
            "https" => Self::Https,
            "ssh" => Self::Ssh,
            "http" => Self::Http,
            "git" => Self::Git,
            _ => return None,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Https => "https",
            Self::Ssh => "ssh",
            Self::Http => "http",
            Self::Git => "git",
        }
    }
}

pub fn is_scp_like_clone_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.contains("://") || trimmed.starts_with('/') {
        return false;
    }
    let Some((user_host, path)) = trimmed.split_once(':') else {
        return false;
    };
    !user_host.is_empty() && !user_host.contains('/') && !path.is_empty() && !path.starts_with("//")
}

pub fn without_remote_url_credentials(url: &str) -> String {
    let trimmed = url.trim();
    if is_scp_like_clone_url(trimmed) {
        let Some((user_host, path)) = trimmed.split_once(':') else {
            return trimmed.to_owned();
        };
        let host = user_host
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(user_host);
        return format!("{host}:{path}");
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return trimmed.to_owned();
    };
    let end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    format!("{scheme}://{host}{}", &rest[end..])
}

pub fn clone_url_protocol(url: &str) -> Option<CloneProtocol> {
    let trimmed = url.trim();
    if is_scp_like_clone_url(trimmed) {
        return Some(CloneProtocol::Ssh);
    }
    let (scheme, _) = trimmed.split_once("://")?;
    CloneProtocol::from_str(scheme)
}

pub fn clone_url_repository_path(url: &str) -> Option<String> {
    let cleaned = without_remote_url_credentials(url);
    let path = if is_scp_like_clone_url(&cleaned) {
        cleaned.split_once(':')?.1.to_owned()
    } else {
        let (_, rest) = cleaned.split_once("://")?;
        rest.split_once('/')?.1.to_owned()
    };
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()?
        .trim_end_matches(".git");
    (!name.is_empty()).then(|| name.to_owned())
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnvironmentOption {
    pub environment_id: String,
    pub label: String,
    pub phase: String,
    pub platform: String,
    pub can_create: bool,
    pub can_browse: bool,
    pub project_count: u32,
}
impl EnvironmentOption {
    pub fn connected(&self) -> bool {
        self.phase == "connected"
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FolderEntry {
    pub name: String,
    pub full_path: String,
    pub is_directory: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DialogStep {
    Machine,
    Folder,
    Clone,
    Create,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CloneToastState {
    Cloning,
    Cloned,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CloneToast {
    pub name: String,
    pub state: CloneToastState,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IgnoredFile {
    pub path: String,
    pub size_bytes: u64,
    pub over_limit: bool,
    pub selected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AddProjectViewState {
    NoMachine,
    NoPermission,
    Disconnected,
    BrowseNoPermission,
    Loading,
    Empty,
    Failed,
    Ready,
}

#[derive(Clone, Debug)]
pub struct AddProjectModel {
    pub environments: Vec<EnvironmentOption>,
    pub selected_environment_id: Option<String>,
    pub step: DialogStep,
    pub base_directory: String,
    pub path: String,
    pub listing_entries: Vec<FolderEntry>,
    pub listing_loaded: bool,
    pub listing_error: Option<String>,
    pub submitting: bool,
    pub form_error: Option<String>,
    pub clone_url: String,
    pub clone_protocol: CloneProtocol,
    pub available_protocols: Vec<CloneProtocol>,
    pub clone_target_directory: String,
    pub ignored_files: Vec<IgnoredFile>,
    pub ignored_search: String,
    pub clone_toast: Option<CloneToast>,
    pub cloning: bool,
    pub pending_keys: std::collections::BTreeSet<String>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
fn flag(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

impl AddProjectModel {
    pub fn from_fixture(value: &Value) -> Self {
        let environments = value
            .get("environments")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(EnvironmentOption {
                            environment_id: text(entry, "environmentId")?,
                            label: text(entry, "label")?,
                            phase: text(entry, "phase").unwrap_or_else(|| "disconnected".into()),
                            platform: text(entry, "platform").unwrap_or_else(|| "linux".into()),
                            can_create: flag(entry, "canCreate", false),
                            can_browse: flag(entry, "canBrowse", false),
                            project_count: entry
                                .get("projectCount")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as u32,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let listing = value.get("listing").cloned().unwrap_or(Value::Null);
        let clone = value.get("clone").cloned().unwrap_or(Value::Null);
        let listing_entries = listing
            .get("entries")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(FolderEntry {
                            name: text(entry, "name")?,
                            full_path: text(entry, "fullPath")?,
                            is_directory: flag(entry, "isDirectory", true),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let ignored_files = clone
            .get("ignoredFiles")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| IgnoredFile {
                        path: text(entry, "path").unwrap_or_default(),
                        size_bytes: entry.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0),
                        over_limit: flag(entry, "overLimit", false),
                        selected: flag(entry, "selected", false),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let base_directory = text(value, "baseDirectory").unwrap_or_default();
        Self {
            environments,
            selected_environment_id: text(value, "initialEnvironmentId"),
            step: DialogStep::Machine,
            base_directory: base_directory.clone(),
            path: base_directory,
            listing_entries,
            listing_loaded: true,
            listing_error: None,
            submitting: false,
            form_error: None,
            clone_url: text(&clone, "repositoryUrl").unwrap_or_default(),
            clone_protocol: CloneProtocol::from_str(
                &text(&clone, "protocol").unwrap_or_else(|| "https".into()),
            )
            .unwrap_or(CloneProtocol::Https),
            available_protocols: clone
                .get("availableProtocols")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(CloneProtocol::from_str)
                        .collect()
                })
                .unwrap_or_default(),
            clone_target_directory: text(&clone, "targetDirectory").unwrap_or_default(),
            ignored_files,
            ignored_search: String::new(),
            clone_toast: None,
            cloning: false,
            pending_keys: Default::default(),
        }
    }
    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }
    pub fn environment(&self) -> Option<&EnvironmentOption> {
        self.selected_environment_id.as_ref().and_then(|id| {
            self.environments
                .iter()
                .find(|environment| &environment.environment_id == id)
        })
    }
    pub fn view_state(&self) -> AddProjectViewState {
        if self.environments.is_empty() {
            return AddProjectViewState::NoMachine;
        }
        let Some(environment) = self.environment() else {
            return AddProjectViewState::NoMachine;
        };
        if !environment.connected() {
            return AddProjectViewState::Disconnected;
        }
        if !environment.can_create {
            return AddProjectViewState::NoPermission;
        }
        if self.step == DialogStep::Folder && !environment.can_browse {
            return AddProjectViewState::BrowseNoPermission;
        }
        if self.submitting {
            return AddProjectViewState::Loading;
        }
        if self.listing_error.is_some() || self.form_error.is_some() {
            return AddProjectViewState::Failed;
        }
        if self.listing_entries.is_empty() && self.listing_loaded {
            return AddProjectViewState::Empty;
        }
        AddProjectViewState::Ready
    }
    pub fn visible_ignored_files(&self) -> Vec<&IgnoredFile> {
        let search = self.ignored_search.to_ascii_lowercase();
        self.ignored_files
            .iter()
            .filter(|file| search.is_empty() || file.path.to_ascii_lowercase().contains(&search))
            .collect()
    }
    pub fn clone_name(&self) -> Option<String> {
        clone_url_repository_path(&self.clone_url)
    }
    pub fn clone_destination(&self) -> Option<String> {
        let name = self.clone_name()?;
        let root = if self.clone_target_directory.trim().is_empty() {
            self.base_directory.trim_end_matches('/')
        } else {
            self.clone_target_directory.trim_end_matches('/')
        };
        Some(format!("{root}/{name}"))
    }
    pub fn perform_command(
        &mut self,
        key: &str,
        command: &ProjectCommand,
        on_command: &OnProjectCommand,
    ) -> ActionOutcome {
        if self.pending_keys.contains(key) {
            return ActionOutcome::Interrupted;
        }
        self.pending_keys.insert(key.to_owned());
        let outcome = on_command(command);
        if let ActionOutcome::Failure(error) = &outcome {
            self.form_error = Some(error.clone());
        }
        self.pending_keys.remove(key);
        outcome
    }
    pub fn select_environment(&mut self, environment_id: &str) {
        if self
            .environments
            .iter()
            .any(|environment| environment.environment_id == environment_id)
        {
            self.selected_environment_id = Some(environment_id.to_owned());
            self.step = DialogStep::Folder;
            self.form_error = None;
        } else {
            self.selected_environment_id = None;
            self.step = DialogStep::Machine;
        }
    }
    pub fn back_to_machines(&mut self) {
        self.step = DialogStep::Machine;
        self.form_error = None;
    }
    pub fn go_to_path(&mut self, path: &str) {
        self.path = path.to_owned();
    }
    pub fn browse_parent(&mut self) {
        let trimmed = self.path.trim_end_matches('/');
        self.path = trimmed
            .rsplit_once('/')
            .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
            .unwrap_or("/")
            .to_owned();
    }
    pub fn open_clone(&mut self) {
        self.step = DialogStep::Clone;
        self.form_error = None;
    }
    pub fn open_create(&mut self) {
        self.step = DialogStep::Create;
        self.form_error = None;
    }
    pub fn set_clone_url(&mut self, url: &str) {
        self.clone_url = url.to_owned();
        if let Some(protocol) = clone_url_protocol(url) {
            if self.available_protocols.contains(&protocol) {
                self.clone_protocol = protocol;
            }
        }
    }
    pub fn clone_url_is_valid(&self) -> bool {
        self.clone_name().is_some()
    }
    pub fn submit_clone(&mut self, on_command: &OnProjectCommand) -> ActionOutcome {
        if !self.clone_url_is_valid() {
            self.form_error = Some(copy::INVALID_URL.to_owned());
            return ActionOutcome::Interrupted;
        }
        let Some(environment) = self.environment().cloned() else {
            return ActionOutcome::Interrupted;
        };
        if !environment.connected() || !environment.can_create {
            return ActionOutcome::Interrupted;
        }
        let command = ProjectCommand::CloneProject {
            environment_id: environment.environment_id,
            url: without_remote_url_credentials(&self.clone_url),
            protocol: self.clone_protocol.label().to_owned(),
            directory: self.clone_destination().unwrap_or_default(),
        };
        let outcome = self.perform_command("clone", &command, on_command);
        if outcome == ActionOutcome::Success {
            self.cloning = true;
            self.clone_toast = self.clone_name().map(|name| CloneToast {
                name,
                state: CloneToastState::Cloning,
                error: None,
            });
        }
        outcome
    }
    pub fn settle_clone(&mut self, state: CloneToastState, error: Option<String>) {
        self.cloning = false;
        if let Some(toast) = &mut self.clone_toast {
            toast.state = state;
            toast.error = error;
        }
    }
    pub fn cancel_clone(&mut self, on_command: &OnProjectCommand) -> ActionOutcome {
        if self.clone_toast.is_none() {
            return ActionOutcome::Interrupted;
        }
        self.perform_command(
            "cancel-clone",
            &ProjectCommand::CancelClone {
                clone_id: "clone-1".into(),
            },
            on_command,
        )
    }
    pub fn retry_clone(&mut self, on_command: &OnProjectCommand) -> ActionOutcome {
        self.submit_clone(on_command)
    }
    pub fn submit_project(&mut self, on_command: &OnProjectCommand) -> ActionOutcome {
        let Some(environment) = self.environment().cloned() else {
            return ActionOutcome::Interrupted;
        };
        if !environment.connected() || !environment.can_create {
            return ActionOutcome::Interrupted;
        }
        if self.step == DialogStep::Create {
            let name = self
                .path
                .trim_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            if name.is_empty() {
                self.form_error = Some(copy::INVALID_NAME.to_owned());
                return ActionOutcome::Interrupted;
            }
            let root = self
                .path
                .trim_end_matches(&name)
                .trim_end_matches('/')
                .to_owned();
            return self.perform_command(
                "create",
                &ProjectCommand::CreateProject {
                    environment_id: environment.environment_id,
                    root,
                    name,
                },
                on_command,
            );
        }
        let path = self.path.trim().to_owned();
        if path.is_empty() {
            self.form_error = Some(copy::INVALID_NAME.to_owned());
            return ActionOutcome::Interrupted;
        }
        self.perform_command(
            "add",
            &ProjectCommand::AddProject {
                environment_id: environment.environment_id,
                path,
            },
            on_command,
        )
    }
    pub fn toggle_ignored(&mut self, path: &str) {
        if let Some(file) = self
            .ignored_files
            .iter_mut()
            .find(|file| file.path == path && !file.over_limit)
        {
            file.selected = !file.selected;
        }
    }
}

pub struct AddProjectScreen {
    theme: Theme,
    model: AddProjectModel,
    on_command: OnProjectCommand,
}
impl AddProjectScreen {
    pub fn new(theme: Theme, model: AddProjectModel, on_command: OnProjectCommand) -> Self {
        Self {
            theme,
            model,
            on_command,
        }
    }
    pub fn model(&self) -> &AddProjectModel {
        &self.model
    }
    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.model.step == DialogStep::Clone {
            return self.clone_step(cx);
        }
        if self.model.step == DialogStep::Folder || self.model.step == DialogStep::Create {
            return self.folder_step(cx);
        }
        let mut rows = div().flex().flex_col().gap_2();
        for environment in &self.model.environments {
            let id = environment.environment_id.clone();
            let label = format!(
                "{} · {}",
                environment.label,
                if environment.connected() {
                    copy::THIS_COMPUTER
                } else {
                    copy::CONNECTING
                }
            );
            rows = rows.child(
                Button::new(format!("add-project-machine-{id}"))
                    .label(label)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .disabled(!environment.can_create)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            this.model.select_environment(&id);
                            cx.notify();
                        },
                    )),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(copy::ADD_PROJECT),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::WHERE_IS_PROJECT),
            )
            .child(rows)
            .child(
                Button::new("add-project-clone-or-create")
                    .label(copy::CLONE_OR_CREATE)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            if let Some(id) = this
                                .model
                                .environments
                                .iter()
                                .find(|environment| {
                                    environment.connected() && environment.can_create
                                })
                                .map(|environment| environment.environment_id.clone())
                            {
                                this.model.select_environment(&id);
                                this.model.open_clone();
                            }
                            cx.notify();
                        },
                    )),
            )
            .into_any_element()
    }
    fn folder_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = self
            .model
            .environment()
            .map(|environment| environment.label.clone())
            .unwrap_or_default();
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(copy::ADD_PROJECT_ON.replace("{label}", &label)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::PICK_FOLDER_CREATED),
            );
        match self.model.view_state() {
            AddProjectViewState::Loading => {
                body = body.child(
                    Skeleton::new("add-project-loading")
                        .shape(SkeletonShape::Block)
                        .size(px(280.), px(24.)),
                );
            }
            AddProjectViewState::Failed => {
                body = body.child(
                    div().text_sm().text_color(self.theme.colors.warning).child(
                        self.model
                            .listing_error
                            .clone()
                            .or_else(|| self.model.form_error.clone())
                            .unwrap_or_default(),
                    ),
                );
            }
            AddProjectViewState::BrowseNoPermission => {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::CANNOT_BROWSE),
                );
            }
            AddProjectViewState::Empty => {
                body = body.child(
                    div()
                        .text_sm()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::NO_FOLDERS),
                );
            }
            AddProjectViewState::Ready => {
                for entry in self
                    .model
                    .listing_entries
                    .iter()
                    .filter(|entry| entry.is_directory)
                {
                    let target = entry.full_path.clone();
                    body = body.child(
                        Button::new(format!("add-project-folder-{}", entry.name))
                            .label(entry.name.clone())
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(
                                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    this.model.go_to_path(&target);
                                    cx.notify();
                                },
                            )),
                    );
                }
            }
            _ => {}
        }
        if let Some(error) = &self.model.form_error {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.warning)
                    .child(error.clone()),
            );
        }
        body = body.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(self.model.path.clone()),
                )
                .child(
                    Button::new("add-project-up")
                        .label("..")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                this.model.browse_parent();
                                cx.notify();
                            },
                        )),
                ),
        );
        body.child(
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new("add-project-back")
                        .label(copy::CANCEL)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                this.model.back_to_machines();
                                cx.notify();
                            },
                        )),
                )
                .child(
                    Button::new("add-project-submit-folder")
                        .label(if self.model.submitting {
                            copy::ADDING
                        } else {
                            copy::ADD_PROJECT
                        })
                        .variant(ButtonVariant::Default)
                        .size(ButtonSize::Sm)
                        .disabled(
                            self.model.submitting
                                || self.model.view_state() != AddProjectViewState::Ready,
                        )
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let _ = this.model.submit_project(&this.on_command.clone());
                                cx.notify();
                            },
                        )),
                ),
        )
        .into_any_element()
    }
    fn clone_step(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = self
            .model
            .environment()
            .map(|environment| environment.label.clone())
            .unwrap_or_default();
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(copy::CLONE_TO.replace("{machine}", &label)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::CLONE_PROTOCOL),
            );
        let mut protocols = div().flex().items_center().gap_2();
        for protocol in self.model.available_protocols.clone() {
            let selected = self.model.clone_protocol == protocol;
            protocols = protocols.child(
                Button::new(format!("add-project-protocol-{}", protocol.label()))
                    .label(protocol.label())
                    .variant(if selected {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            this.model.clone_protocol = protocol;
                            cx.notify();
                        },
                    )),
            );
        }
        body = body.child(protocols).child(
            div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(without_remote_url_credentials(&self.model.clone_url)),
        );
        if let Some(destination) = self.model.clone_destination() {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(destination),
            );
        }
        for file in self.model.visible_ignored_files() {
            let path = file.path.clone();
            let selected = file.selected;
            let label = format!(
                "{} · {}",
                file.path,
                if file.over_limit {
                    copy::OVER_1MB
                } else if file.selected {
                    "selected"
                } else {
                    "not selected"
                }
            );
            body = body.child(
                Button::new(format!("add-project-ignored-{path}"))
                    .label(label)
                    .variant(if selected {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(ButtonSize::Xs)
                    .disabled(file.over_limit)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            this.model.toggle_ignored(&path);
                            cx.notify();
                        },
                    )),
            );
        }
        if let Some(toast) = &self.model.clone_toast {
            let label = match toast.state {
                CloneToastState::Cloning => copy::CLONING.replace("{name}", &toast.name),
                CloneToastState::Cloned => copy::CLONED.replace("{name}", &toast.name),
                CloneToastState::Failed => copy::FAILED_CLONE.replace("{name}", &toast.name),
                CloneToastState::Cancelled => copy::CANCELLED_CLONE.replace("{name}", &toast.name),
            };
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Badge::new("add-project-clone-badge", label)
                            .variant(if toast.state == CloneToastState::Failed {
                                BadgeVariant::Warning
                            } else {
                                BadgeVariant::Secondary
                            })
                            .size(BadgeSize::Sm),
                    )
                    .when(toast.state == CloneToastState::Cloning, |this| {
                        this.child(
                            Button::new("add-project-cancel-clone")
                                .label(copy::CANCEL)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(
                                    |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                        let _ = this.model.cancel_clone(&this.on_command.clone());
                                        cx.notify();
                                    },
                                )),
                        )
                    })
                    .when(toast.state == CloneToastState::Failed, |this| {
                        this.child(
                            Button::new("add-project-retry-clone")
                                .label(copy::RETRY)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(
                                    |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                        let _ = this.model.retry_clone(&this.on_command.clone());
                                        cx.notify();
                                    },
                                )),
                        )
                    }),
            );
        }
        body.child(
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new("add-project-clone-back")
                        .label(copy::CANCEL)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                this.model.back_to_machines();
                                cx.notify();
                            },
                        )),
                )
                .child(
                    Button::new("add-project-clone-submit")
                        .label(if self.model.cloning {
                            copy::ADDING
                        } else {
                            copy::CLONE
                        })
                        .variant(ButtonVariant::Default)
                        .size(ButtonSize::Sm)
                        .disabled(self.model.cloning || !self.model.clone_url_is_valid())
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let _ = this.model.submit_clone(&this.on_command.clone());
                                cx.notify();
                            },
                        )),
                ),
        )
        .into_any_element()
    }
}

impl Render for AddProjectScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let content = self.content(cx);
        div()
            .id("add-project-screen")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .flex()
            .justify_center()
            .items_center()
            .p_6()
            .child(
                div()
                    .w_full()
                    .max_w(px(560.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.surface_raised)
                    .p_6()
                    .child(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: AddProjectModel,
    on_command: OnProjectCommand,
) -> Task<Result<(AnyWindowHandle, Entity<AddProjectScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let model = model.clone();
        let on_command = Arc::clone(&on_command);
        cx.new(move |_| AddProjectScreen::new(theme, model, on_command))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "U7";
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
