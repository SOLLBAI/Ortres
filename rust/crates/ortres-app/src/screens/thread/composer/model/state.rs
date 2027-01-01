//! What the user picked, and how a pick reaches the thread.

use gpui_kit::assets::IconName;
use gpui_kit::*;
use ortres_client::provider_skills::{find_provider, text};
use ortres_client::store::Row;
use ortres_shared::project_settings::{
    LegacyProjectSettingsFields, NewThreadEnvModeInput, ResolvedProjectSettings, ThreadEnvMode,
    resolve_new_thread_env_mode, resolve_project_settings,
};
use serde_json::{Value, json};

use ortres_shared::usage_limits::{NewThreadModelInput, resolve_new_thread_model_selection};

use super::catalog::{find_model, starting_selection};
use super::options::{Control, controls, with_option};
use super::strings as copy;
use crate::live;
use crate::screens::thread::composer::draft::Notice;
use crate::screens::thread::composer::popup::PopupKind;
use crate::screens::thread::composer::send::{Workspace, chosen_workspace};
use crate::screens::thread::composer::state::{Composer, now_ms};

/// `DEFAULT_RUNTIME_MODE`
const DEFAULT_RUNTIME_MODE: &str = "full-access";

/// `runtimeModeConfig`: the mode, its name, what it does, and its icon.
pub const RUNTIME_MODES: [(&str, &str, &str, IconName); 4] = [
    (
        "approval-required",
        "Supervised",
        "Ask before commands and file changes.",
        IconName::Lock,
    ),
    (
        "auto-accept-edits",
        "Auto-accept edits",
        "Auto-approve edits, ask before other actions.",
        IconName::PenLine,
    ),
    (
        "auto",
        "Auto",
        "Supported providers approve routine actions; others still ask.",
        IconName::ShieldCheck,
    ),
    (
        "full-access",
        "Full access",
        "Allow commands and edits without prompts.",
        IconName::ShieldOff,
    ),
];

#[derive(Default)]
pub struct Picks {
    /// A `ModelSelection` that the thread does not have yet.
    pub model: Option<Value>,
    pub runtime_mode: Option<String>,
    /// The models a new thread is sent to, each in a worktree of its own.
    pub fanout: Option<Vec<Value>>,
    /// The agent profile a new thread starts as.
    pub profile: Option<Value>,
    /// The provider whose models the picker lists; `None` for the favorites.
    pub(super) tab: Option<String>,
    pub(super) shows_legacy: bool,
}

impl Picks {
    pub fn new(model: Option<Value>, runtime_mode: Option<String>, profile: Option<Value>) -> Self {
        Self {
            model,
            runtime_mode,
            profile,
            ..Self::default()
        }
    }

    /// What a message that is not sent keeps of them while its window is closed.
    pub fn kept(&self) -> Self {
        Self::new(
            self.model.clone(),
            self.runtime_mode.clone(),
            self.profile.clone(),
        )
    }
}

/// The default model of a new thread was passed over, its usage window being used up.
pub struct Fallback {
    /// The `ModelSelection` it would have been.
    pub default: Value,
    pub instance: Value,
    /// The provider passed over, a `ServerProvider`.
    pub provider: Value,
    pub resets_at: Option<String>,
}

/// The settings a new thread of `project` starts from.
fn project_settings(config: &Value, project: &Row) -> Option<ResolvedProjectSettings> {
    let settings = config.get("settings")?.as_object()?;
    let selection = project.get("defaultModelSelection").cloned();
    let legacy = LegacyProjectSettingsFields {
        default_model_selection: selection.and_then(|held| serde_json::from_value(held).ok()),
        default_thread_env_mode: match project.str("defaultThreadEnvMode") {
            Some("worktree") => Some(ThreadEnvMode::Worktree),
            Some("local") => Some(ThreadEnvMode::Local),
            _ => None,
        },
    };
    Some(resolve_project_settings(
        settings,
        Some(project.id()),
        Some(&legacy),
        Some(None),
    ))
}

impl Composer {
    /// The model that answers the next message.
    pub fn selection(&self, cx: &App) -> Option<Value> {
        let held = self.picks.model.clone();
        if let Some(held) = held.or_else(|| self.info.model_selection.clone()) {
            return Some(held);
        }
        if self.thread_id().is_some() {
            return None;
        }
        Some(self.new_thread_model(cx)?.0)
    }

    /// What a new thread starts with while nothing is picked (`draftModelResolution`).
    pub fn new_thread_model(&self, cx: &App) -> Option<(Value, Option<Fallback>)> {
        let config = self.config(cx)?;
        let settings = self
            .project
            .as_ref()
            .and_then(|project| project_settings(&config, project));
        let configured = settings
            .as_ref()
            .and_then(|resolved| resolved.settings.get("defaultModelSelection"));
        let default = starting_selection(&config, configured)?;
        let server = config["settings"].as_object();
        let other = server.and_then(|settings| settings.get("fallbackModelSelection"));
        let providers = config["providers"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let resolved = resolve_new_thread_model_selection(NewThreadModelInput {
            default_selection: Some(&default),
            explicit_selection: None,
            fallback_selection: other.filter(|other| !other.is_null()),
            providers,
            now: now_ms(),
            settings: server,
            project_id: self.project.as_ref().map(Row::id),
        });
        let fallback =
            resolved
                .fallback
                .zip(resolved.selection)
                .map(|((provider, resets_at), instead)| Fallback {
                    default: default.clone(),
                    instance: instead.clone(),
                    provider: provider.clone(),
                    resets_at: resets_at.map(str::to_owned),
                });
        match &fallback {
            Some(held) => Some((held.instance.clone(), fallback)),
            None => Some((default, None)),
        }
    }

    pub fn runtime_mode(&self, cx: &App) -> String {
        let held = self.picks.runtime_mode.clone();
        held.or_else(|| self.info.runtime_mode.clone())
            .unwrap_or_else(|| self.default_runtime_mode(cx))
    }

    /// The mode that new threads of the project start with.
    pub(super) fn default_runtime_mode(&self, cx: &App) -> String {
        let configured = || {
            let config = self.config(cx)?;
            let resolved = project_settings(&config, self.project.as_ref()?)?;
            let mode = resolved.settings.get("defaultRuntimeMode")?;
            Some(mode.as_str()?.to_owned())
        };
        configured().unwrap_or_else(|| DEFAULT_RUNTIME_MODE.to_owned())
    }

    pub fn new_workspace(&self, project: &Row, cx: &App) -> Workspace {
        let context = self.context();
        let bar = context.map(|context| context.read(cx).new_thread().clone());
        // A choice made for another project says nothing about this one.
        let bar = bar.filter(|bar| {
            bar.project_id
                .as_deref()
                .is_none_or(|id| id == project.id())
        });
        if let Some(bar) = &bar {
            if let Some(strategy) = chosen_workspace(bar) {
                return Workspace::Chosen(strategy);
            }
            if bar.new_worktree == Some(true)
                && let Some(cwd) = project.str("workspaceRoot")
            {
                return Workspace::Worktree {
                    cwd: cwd.to_owned(),
                    from_origin: bar.start_from_origin,
                    repositories: bar.repositories.clone(),
                };
            }
        }
        let config = self.config(cx);
        let resolved = config
            .as_deref()
            .and_then(|config| project_settings(config, project));
        let (Some(resolved), Some(cwd)) = (resolved, project.str("workspaceRoot")) else {
            return Workspace::Local;
        };
        let snapshot = self
            .shell
            .as_ref()
            .and_then(|shell| shell.snapshot.as_ref());
        let has_threads = snapshot.is_some_and(|snapshot| {
            let mut threads = snapshot.threads.iter();
            threads.any(|thread| thread.str("projectId") == Some(project.id()))
        });
        let new_projects_root = config
            .as_deref()
            .and_then(|config| config.get("newProjectsRoot"));
        let mode = resolve_new_thread_env_mode(&NewThreadEnvModeInput {
            project_settings: &resolved,
            workspace_root: Some(cwd),
            new_projects_root: new_projects_root.and_then(Value::as_str),
            project_has_threads: has_threads,
        });
        if mode == ThreadEnvMode::Local {
            return Workspace::Local;
        }
        let from_origin = resolved.settings.get("newWorktreesStartFromOrigin");
        Workspace::Worktree {
            cwd: cwd.to_owned(),
            from_origin: from_origin == Some(&Value::Bool(true)),
            repositories: bar.and_then(|bar| bar.repositories),
        }
    }

    /// The options of the model that answers next.
    pub(super) fn controls(&self, cx: &App) -> Vec<Control> {
        let (Some(config), Some(selection)) = (self.config(cx), self.selection(cx)) else {
            return Vec::new();
        };
        let ids = text(&selection, "instanceId").zip(text(&selection, "model"));
        ids.and_then(|(instance_id, model)| find_model(&config, instance_id, model))
            .map(|model| controls(model, &selection))
            .unwrap_or_default()
    }

    /// The option that says how hard the model thinks.
    pub(super) fn effort(&self, cx: &App) -> Option<Control> {
        let mut controls = self.controls(cx);
        controls.retain(|control| !control.is_speed());
        // A model without a level of reasoning shows its first list instead.
        let at = controls.iter().position(|control| control.is_reasoning);
        let at = at.or_else(|| controls.iter().position(|control| !control.is_switch()))?;
        Some(controls.swap_remove(at))
    }

    /// One level of reasoning up or down, stopping at the ends.
    pub(in crate::screens::thread::composer) fn step_effort(
        &mut self,
        is_up: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(effort) = self.effort(cx) else {
            return;
        };
        let current = effort.current_level().unwrap_or_default();
        let next = if is_up {
            current + 1
        } else {
            current.saturating_sub(1)
        };
        if let Some(level) = effort.levels.get(next).filter(|_| next != current) {
            self.pick_option_value(&effort.id, json!(level.id), window, cx);
        }
    }

    /// The place of the current mode in [`Self::offered_modes`].
    pub(super) fn mode_index(&self, cx: &App) -> usize {
        let mode = self.runtime_mode(cx);
        let mut offered = self.offered_modes(cx).into_iter();
        let index = offered.position(|index| RUNTIME_MODES[index].0 == mode);
        index.unwrap_or_default()
    }

    /// Names a mode before it is picked.
    pub(super) fn preview_mode(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(popup) = &mut self.popup {
            match &mut popup.nested {
                Some((PopupKind::Permissions, shown)) => *shown = index,
                _ if popup.kind == PopupKind::Permissions => popup.highlighted = index,
                _ => return,
            }
            cx.notify();
        }
    }

    pub fn open_effort(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(effort) = self.effort(cx).filter(|effort| !effort.is_switch()) else {
            return;
        };
        let current = effort.current_level().unwrap_or_default();
        self.toggle_popup_at(PopupKind::Effort, current, window, cx);
    }

    pub fn open_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_favorites = self
            .config(cx)
            .is_some_and(|config| super::view::favorites(&config).next().is_some());
        let selection = self.selection(cx);
        let instance = selection.as_ref().and_then(|held| text(held, "instanceId"));
        self.picks.tab = instance.filter(|_| !has_favorites).map(str::to_owned);
        self.picks.shows_legacy = false;
        self.toggle_popup(PopupKind::Models, Some(copy::SEARCH), window, cx);
    }

    pub(super) fn pick_model(
        &mut self,
        instance_id: String,
        model: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picks.fanout = None;
        self.choose_model(&instance_id, &model, window, cx);
        self.close_popup(window, cx);
    }

    /// Shift on a model adds it to the ones a new thread is sent to, or takes it out. With one
    /// left it is an ordinary pick again.
    pub(super) fn toggle_model(
        &mut self,
        instance_id: &str,
        model: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut models = self.picks.fanout.clone().unwrap_or_else(|| {
            let current = self.selection(cx);
            current.into_iter().collect()
        });
        let is_same = |held: &Value| {
            text(held, "instanceId") == Some(instance_id) && text(held, "model") == Some(model)
        };
        match models.iter().position(is_same) {
            Some(at) => {
                models.remove(at);
            }
            None => models.push(json!({ "instanceId": instance_id, "model": model })),
        }
        if models.len() > 1 {
            self.picks.fanout = Some(models);
            cx.notify();
            return;
        }
        self.picks.fanout = None;
        if let Some(left) = models.first()
            && let (Some(instance_id), Some(model)) =
                (text(left, "instanceId"), text(left, "model"))
        {
            self.choose_model(instance_id, model, window, cx);
        }
        cx.notify();
    }

    /// Whether the model is one of several chosen; `None` while only one can be.
    pub(super) fn is_fanned_out(&self, instance_id: &str, model: &str) -> Option<bool> {
        let models = self.picks.fanout.as_ref()?;
        Some(models.iter().any(|held| {
            text(held, "instanceId") == Some(instance_id) && text(held, "model") == Some(model)
        }))
    }

    /// Makes this the model, unless it is already.
    pub(super) fn choose_model(
        &mut self,
        instance_id: &str,
        model: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_current = self.selection(cx).is_some_and(|held| {
            text(&held, "instanceId") == Some(instance_id) && text(&held, "model") == Some(model)
        });
        if is_current {
            return;
        }
        let usage = json!({ "recordModelUsage": {
            "provider": instance_id, "model": model, "lastUsedAt": now_ms(),
        } });
        self.update_settings(usage, cx);
        let selection = json!({ "instanceId": instance_id, "model": model });
        self.pick_selection(selection, window, cx);
    }

    pub(super) fn pick_option_value(
        &mut self,
        id: &str,
        value: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(selection) = self.selection(cx) {
            let next = with_option(&selection, &self.controls(cx), id, value);
            self.pick_selection(next, window, cx);
        }
    }

    /// A pick on the thread's own provider holds at once. Another provider takes over with the
    /// next message, which carries the pick.
    fn pick_selection(&mut self, next: Value, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let held = self.info.instance_id();
        let is_same = held.is_some() && text(&next, "instanceId") == held;
        self.picks.model = Some(next.clone());
        if !is_same {
            return;
        }
        if let Some(refusal) = self.refusal(cx) {
            self.report(refusal, window, cx);
            return;
        }
        let fields = json!({ "modelSelection": next });
        self.command(
            cx,
            "thread.model-selection.set",
            fields,
            move |this, result, window, cx| {
                if this.picks.model.as_ref() != Some(&next) {
                    return;
                }
                if let Err(error) = result {
                    this.picks.model = None;
                    let detail = format!("This model pick was not saved. {error}");
                    let notice = Notice::error(copy::MODEL_FAILED).detail(detail);
                    this.report(notice, window, cx);
                }
            },
        );
    }

    /// Lets go of a pick once the thread has it.
    pub fn settle_picks(&mut self) {
        if self.picks.model.is_some() && self.picks.model == self.info.model_selection {
            self.picks.model = None;
        }
        if self.picks.runtime_mode.is_some() && self.picks.runtime_mode == self.info.runtime_mode {
            self.picks.runtime_mode = None;
        }
    }

    /// The modes the provider has, as indexes of [`RUNTIME_MODES`].
    pub(super) fn offered_modes(&self, cx: &App) -> Vec<usize> {
        let config = self.config(cx);
        let selection = self.selection(cx);
        let supported = config
            .as_deref()
            .zip(selection.as_ref())
            .and_then(|(config, held)| find_provider(config, text(held, "instanceId")?))
            .and_then(|provider| provider.get("supportedRuntimeModes")?.as_array())
            .filter(|modes| !modes.is_empty());
        let is_offered = |mode: &str| {
            supported.is_none_or(|modes| modes.iter().any(|supported| supported == mode))
        };
        (0..RUNTIME_MODES.len())
            .filter(|index| is_offered(RUNTIME_MODES[*index].0))
            .collect()
    }

    pub(super) fn pick_mode(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let offered = self.offered_modes(cx);
        match &mut self.popup {
            Some(popup) if popup.nested.is_some() => popup.nested = None,
            _ => self.close_popup(window, cx),
        }
        cx.notify();
        let Some(index) = offered.get(index) else {
            return;
        };
        let mode = RUNTIME_MODES[*index].0.to_owned();
        if mode == self.runtime_mode(cx) {
            return;
        }
        if self.thread_id().is_some()
            && let Some(refusal) = self.refusal(cx)
        {
            self.report(refusal, window, cx);
            return;
        }
        self.picks.runtime_mode = Some(mode.clone());
        if self.thread_id().is_none() {
            return;
        }
        let fields = json!({ "runtimeMode": mode });
        self.command(
            cx,
            "thread.runtime-mode.set",
            fields,
            |this, result, window, cx| {
                if let Err(error) = result {
                    this.picks.runtime_mode = None;
                    let notice = Notice::error(copy::PERMISSIONS_FAILED).detail(error.to_string());
                    this.report(notice, window, cx);
                }
            },
        );
    }

    /// Changes what the server remembers about models. A failure leaves the list as it was.
    pub(super) fn update_settings(&mut self, patch: Value, cx: &mut Context<Self>) {
        let payload = json!({ "patch": patch });
        live::call(cx, "server.updateSettings", payload, |_, _, cx| cx.notify());
    }
}
