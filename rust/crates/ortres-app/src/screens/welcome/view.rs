//! The page of `WelcomePage.tsx`: agents, projects from their history, and Start.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    Candidate, ProviderInfo, ProviderState, codex_needs_setup, group_onboarding_projects,
    group_welcome_agents, is_broken_version, is_new_onboarding_project,
    partition_onboarding_projects, resolve_onboarding_project_id, split_onboarding_project_path,
    strings, welcome_agent_state,
};
use crate::data::{LOCAL_ENVIRONMENT, ORCHESTRATION_OPERATE, PROVIDERS_MANAGE};
use crate::live::commands::{holds, new_id, notify, notify_failure, now_ms, reason};
use crate::live::{self, Live};
use crate::screens::settings::inference;
use crate::screens::settings::providers::{self, ProvidersScreen, driver_label};
use crate::shell::navigate;
use crate::theme::Theme;
use crate::ui::{BrandIcon, Button, ButtonSize, ButtonVariant};

/// What of the server the page draws.
#[derive(Clone, Debug, Default)]
struct Snapshot {
    config: Option<Arc<Value>>,
    /// Environment, folder and id of every project.
    projects: Vec<(String, String, String)>,
}

impl Snapshot {
    fn read(cx: &App) -> Self {
        let Some(live) = Live::get(cx) else {
            return Self::default();
        };
        let config = live.server_config();
        let environment = config
            .as_ref()
            .and_then(|config| config["environment"]["environmentId"].as_str())
            .unwrap_or(LOCAL_ENVIRONMENT)
            .to_owned();
        let shell = live.shell();
        let projects = shell
            .as_ref()
            .and_then(|shell| shell.snapshot.as_ref())
            .map(|snapshot| {
                snapshot
                    .projects
                    .iter()
                    .map(|row| {
                        let root = row.str("workspaceRoot").unwrap_or_default().to_owned();
                        (environment.clone(), root, row.id().to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self { config, projects }
    }

    fn value(&self) -> &Value {
        self.config.as_deref().unwrap_or(&Value::Null)
    }

    fn environment(&self) -> &str {
        self.value()["environment"]["environmentId"]
            .as_str()
            .unwrap_or(LOCAL_ENVIRONMENT)
    }

    fn label(&self) -> &str {
        self.value()["environment"]["label"]
            .as_str()
            .unwrap_or(strings::THIS_COMPUTER)
    }

    fn history_allowed(&self) -> bool {
        self.value()["settings"]["enableAgentHistoryImport"] == true
    }

    fn providers(&self) -> Vec<ProviderInfo> {
        let providers = self.value()["providers"].as_array();
        providers
            .into_iter()
            .flatten()
            .filter_map(provider_info)
            .collect()
    }

    fn message(&self, instance: &str) -> Option<String> {
        let provider = self.value()["providers"]
            .as_array()?
            .iter()
            .find(|provider| provider["instanceId"] == instance)?;
        [
            &provider["unavailableReason"],
            &provider["compatibilityAdvisory"]["message"],
            &provider["message"],
        ]
        .into_iter()
        .find_map(|value| value.as_str().map(str::to_owned))
    }
}

pub(super) fn provider_info(value: &Value) -> Option<ProviderInfo> {
    let driver = value["driver"].as_str()?;
    let text = |value: &Value| value.as_str().map(str::to_owned);
    Some(ProviderInfo {
        instance_id: text(&value["instanceId"])?,
        driver: driver.to_owned(),
        name: text(&value["displayName"]).unwrap_or_else(|| driver_label(driver).to_owned()),
        enabled: value["enabled"] != false,
        installed: value["installed"] == true,
        status: text(&value["status"]).unwrap_or_default(),
        auth_status: text(&value["auth"]["status"]).unwrap_or_default(),
        compatibility: text(&value["compatibilityAdvisory"]["status"]),
    })
}

/// The instance with its agent switched on, as `turnedOnInstance` in the web app.
pub(super) fn turned_on_instance(instance: &Value) -> Value {
    let mut instance = instance.clone();
    instance["enabled"] = json!(true);
    if instance["config"]["enabled"] == false {
        instance["config"]["enabled"] = json!(true);
    }
    instance
}

/// Why an agent that was found cannot be used yet, as `getProviderSummary`.
fn headline(provider: &ProviderInfo) -> &'static str {
    if !provider.enabled || provider.status == "disabled" {
        strings::DISABLED
    } else if !provider.installed {
        strings::NOT_FOUND
    } else if provider.auth_status == "unauthenticated" {
        strings::NOT_AUTHENTICATED
    } else if provider.status == "error" {
        strings::UNAVAILABLE
    } else {
        strings::NEEDS_ATTENTION
    }
}

fn candidate(environment: &str, value: &Value) -> Option<Candidate> {
    let text = |value: &Value| value.as_str().map(str::to_owned);
    Some(Candidate {
        environment_id: environment.to_owned(),
        path: text(&value["path"])?,
        title: text(&value["title"]).unwrap_or_default(),
        git_remote_key: text(&value["git"]["remoteKey"]),
        git_repository: text(&value["git"]["repository"]),
        has_git: value["git"].is_object(),
        thread_count: value["threadCount"]
            .as_u64()
            .and_then(|count| u32::try_from(count).ok())
            .unwrap_or_default(),
        last_active_at: text(&value["lastActiveAt"]),
        project_id: text(&value["projectId"]),
    })
}

#[derive(Clone, Debug)]
enum Scan {
    NotAsked,
    Pending,
    Loaded {
        candidates: Vec<Candidate>,
        truncated: bool,
    },
    Failed(String),
}

/// What the person picked. Unlisted projects follow the default.
#[derive(Clone, Debug, Default)]
pub(super) struct Selection {
    pub(super) known: BTreeSet<String>,
    pub(super) keys: BTreeSet<String>,
}

/// The candidates that Start would import: by default the recent new ones.
pub(super) fn selected<'a>(
    candidates: &'a [Candidate],
    projects: &[(String, String, String)],
    selection: Option<&Selection>,
    now_ms: i64,
) -> Vec<&'a Candidate> {
    let (_, recent) = partition_onboarding_projects(candidates, now_ms);
    let recent: BTreeSet<String> = recent
        .iter()
        .filter(|it| is_new_onboarding_project(projects, &it.environment_id, it))
        .map(Candidate::key)
        .collect();
    candidates
        .iter()
        .filter(|candidate| {
            let key = candidate.key();
            match selection {
                Some(selection) if selection.known.contains(&key) => selection.keys.contains(&key),
                _ => recent.contains(&key),
            }
        })
        .collect()
}

/// What checking the box above the list picks.
pub(super) fn default_keys(
    candidates: &[Candidate],
    projects: &[(String, String, String)],
    now_ms: i64,
) -> BTreeSet<String> {
    let new = |it: &&Candidate| is_new_onboarding_project(projects, &it.environment_id, it);
    let recent: BTreeSet<String> = selected(candidates, projects, None, now_ms)
        .into_iter()
        .map(Candidate::key)
        .collect();
    if !recent.is_empty() {
        return recent;
    }
    let fresh: BTreeSet<String> = candidates.iter().filter(new).map(Candidate::key).collect();
    if !fresh.is_empty() {
        return fresh;
    }
    candidates.iter().map(Candidate::key).collect()
}

pub struct WelcomeView {
    /// Recorded data for pictures; the page then reads nothing else.
    fixed: Option<Snapshot>,
    seen: Snapshot,
    refreshed: bool,
    scan: Scan,
    selection: Option<Selection>,
    reviewing: bool,
    /// `None` opens the list once the checks found no agent.
    more: Option<bool>,
    /// Groups whose open state was toggled from their default.
    toggled: BTreeSet<String>,
    importing: bool,
    imported: u64,
    failed: u64,
    landing: Option<String>,
    local: Option<(Entity<inference::LocalSetup>, Subscription)>,
    registry: Option<(Entity<ProvidersScreen>, Subscription)>,
    _live: Subscription,
}

#[derive(Clone, Copy)]
pub enum Picture {
    /// A new install on a computer without agents.
    First,
    Start,
    Review,
}

/// Recorded data for pictures, which asks no server.
pub fn recorded(picture: Picture, window: &mut Window, cx: &mut App) -> AnyView {
    let recorded = match picture {
        Picture::First => include_str!("first.json"),
        Picture::Start | Picture::Review => include_str!("fixture.json"),
    };
    let data: Value = serde_json::from_str(recorded).unwrap_or_default();
    cx.new(|cx| {
        let mut view = WelcomeView::new(window, cx);
        view.fixed = Some(Snapshot {
            config: Some(Arc::new(data["config"].clone())),
            projects: Vec::new(),
        });
        view.seen = view.fixed.clone().unwrap_or_default();
        view.open_when_none_found();
        if matches!(picture, Picture::Review) {
            view.scanned(&data["scan"]);
            view.reviewing = true;
        }
        view
    })
    .into()
}

impl WelcomeView {
    pub(super) fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let live = cx.observe_global::<Live>(|view, cx| {
            view.read(cx);
            cx.notify();
        });
        let mut view = Self {
            fixed: None,
            seen: Snapshot::default(),
            refreshed: false,
            scan: Scan::NotAsked,
            selection: None,
            reviewing: false,
            more: None,
            toggled: BTreeSet::new(),
            importing: false,
            imported: 0,
            failed: 0,
            landing: None,
            local: None,
            registry: None,
            _live: live,
        };
        view.read(cx);
        view
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if self.fixed.is_some() {
            return;
        }
        self.seen = Snapshot::read(cx);
        self.open_when_none_found();
        if !self.refreshed && self.seen.config.is_some() {
            self.refreshed = true;
            self.refresh(None, cx);
        }
    }

    /// Opens the list once the checks find nothing, and never closes it again by itself.
    fn open_when_none_found(&mut self) {
        let agents = group_welcome_agents(&self.seen.providers());
        if self.more.is_none()
            && !agents.checking
            && agents.found.is_empty()
            && !agents.available.is_empty()
        {
            self.more = Some(true);
        }
    }

    fn use_local_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = Theme::installed(cx).clone();
        let dialog = cx.new(|cx| inference::LocalSetup::new(theme, window, cx));
        let closed = cx.subscribe(&dialog, |this, _, _: &inference::Closed, cx| {
            this.local = None;
            this.refresh(None, cx);
            cx.notify();
        });
        self.local = Some((dialog, closed));
        cx.notify();
    }

    fn browse_registry(&mut self, cx: &mut Context<Self>) {
        let theme = Theme::installed(cx).clone();
        let dialog = cx.new(|cx| ProvidersScreen::browse_registry(theme, cx));
        let watched = cx.observe(&dialog, |this, dialog, cx| {
            if !dialog.read(cx).is_adding() {
                this.registry = None;
                this.refresh(None, cx);
                cx.notify();
            }
        });
        self.registry = Some((dialog, watched));
        cx.notify();
    }

    fn refresh(&mut self, instance: Option<String>, cx: &mut Context<Self>) {
        let payload = match instance {
            Some(instance) => json!({ "instanceId": instance }),
            None => json!({}),
        };
        // The list itself comes back through the server's configuration.
        live::call(cx, "server.refreshProviders", payload, |_, _, _| {});
    }

    fn turn_on(&mut self, provider: &ProviderInfo, window: &mut Window, cx: &mut Context<Self>) {
        let id = provider.instance_id.clone();
        let stored = &self.seen.value()["settings"]["providerInstances"][&id];
        let instance = if stored.is_object() {
            stored.clone()
        } else {
            json!({ "driver": provider.driver })
        };
        let payload = json!({
            "patch": {},
            "providerInstanceMutation": {
                "operation": "upsert",
                "instanceId": id,
                "instance": turned_on_instance(&instance),
            },
        });
        let handle = window.window_handle();
        let title = strings::COULD_NOT_TURN_ON.replace("{agent}", &provider.name);
        live::call(
            cx,
            "server.updateSettings",
            payload,
            move |this, result, cx| match result {
                Ok(_) => this.refresh(Some(id), cx),
                Err(error) => notify_failure(handle, title, &error, cx),
            },
        );
    }

    fn scanned(&mut self, result: &Value) {
        let environment = self.seen.environment().to_owned();
        let found = result["candidates"].as_array();
        self.scan = Scan::Loaded {
            candidates: found
                .into_iter()
                .flatten()
                .filter_map(|value| candidate(&environment, value))
                .collect(),
            truncated: result["truncated"] == true,
        };
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        self.scan = Scan::Pending;
        // Looking must not choose for the person: nothing is imported until they pick.
        self.selection = None;
        live::call(cx, "agentSessions.scan", json!({}), |this, result, cx| {
            match result {
                Ok(result) => {
                    this.scanned(&result);
                    let keys = this.candidates().iter().map(Candidate::key).collect();
                    this.selection = Some(Selection {
                        known: keys,
                        keys: BTreeSet::new(),
                    });
                }
                Err(error) => this.scan = Scan::Failed(reason(&error)),
            }
            cx.notify();
        });
        cx.notify();
    }

    fn candidates(&self) -> &[Candidate] {
        match &self.scan {
            Scan::Loaded { candidates, .. } => candidates,
            _ => &[],
        }
    }

    fn chosen(&self) -> Vec<Candidate> {
        let selection = self.selection.as_ref();
        selected(self.candidates(), &self.seen.projects, selection, now_ms())
            .into_iter()
            .cloned()
            .collect()
    }

    fn pick(&mut self, keys: BTreeSet<String>, cx: &mut Context<Self>) {
        self.selection = Some(Selection {
            known: self.candidates().iter().map(Candidate::key).collect(),
            keys,
        });
        cx.notify();
    }

    fn set_picked(&mut self, of: &[String], on: bool, cx: &mut Context<Self>) {
        let mut keys: BTreeSet<String> = self.chosen().iter().map(Candidate::key).collect();
        for key in of {
            if on {
                keys.insert(key.clone());
            } else {
                keys.remove(key);
            }
        }
        self.pick(keys, cx);
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        let selection = if holds(cx, ORCHESTRATION_OPERATE) {
            self.chosen()
        } else {
            Vec::new()
        };
        self.importing = true;
        super::gate::hold(window.window_handle(), cx);
        self.imported = 0;
        self.failed = 0;
        self.landing = None;
        self.import_next(selection, window.window_handle(), cx);
        cx.notify();
    }

    /// Makes each project, then reads its history, one at a time.
    fn import_next(
        &mut self,
        mut rest: Vec<Candidate>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        if rest.is_empty() {
            return self.finish(window, cx);
        }
        let next = rest.remove(0);
        let environment = &next.environment_id;
        if let Some(project) =
            resolve_onboarding_project_id(&self.seen.projects, environment, &next)
        {
            return self.import_history(project, next, rest, window, cx);
        }
        let project = new_id();
        let payload = json!({
            "type": "project.create",
            "commandId": new_id(),
            "projectId": project,
            "title": next.title,
            "workspaceRoot": next.path,
            "createdAt": crate::screens::snooze::iso_from_ms(now_ms()),
        });
        live::call(
            cx,
            "projects.mutate",
            payload,
            move |this, result, cx| match result {
                Ok(_) => this.import_history(project, next, rest, window, cx),
                Err(error) => {
                    notify_failure(window, strings::IMPORT_HISTORY_FAILED, &error, cx);
                    this.failed += u64::from(next.thread_count);
                    this.import_next(rest, window, cx);
                }
            },
        );
    }

    fn import_history(
        &mut self,
        project: String,
        next: Candidate,
        rest: Vec<Candidate>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let payload = json!({ "projectId": project, "expectedWorkspaceRoot": next.path });
        live::call(
            cx,
            "agentSessions.import",
            payload,
            move |this, result, cx| {
                match result {
                    Ok(result) => {
                        let imported = result["importedCount"].as_u64().unwrap_or_default();
                        this.imported += imported;
                        this.failed += result["skippedCount"].as_u64().unwrap_or_default();
                        if imported > 0 || this.landing.is_none() {
                            this.landing = Some(project);
                        }
                    }
                    Err(error) => {
                        notify_failure(window, strings::IMPORT_HISTORY_FAILED, &error, cx);
                        this.failed += u64::from(next.thread_count);
                    }
                }
                this.import_next(rest, window, cx);
            },
        );
    }

    fn finish(&mut self, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.importing = false;
        super::gate::release(cx);
        cx.notify();
        if super::gate::complete(cx).is_err() {
            let note =
                gpui_kit::component::notification::Notification::error(strings::SETTINGS_NOT_SAVED)
                    .title(strings::COULD_NOT_FINISH);
            return notify(window, note, cx);
        }
        use gpui_kit::component::notification::Notification;
        if self.failed > 0 {
            let message =
                strings::THREADS_NOT_IMPORTED.replace("{count}", &self.failed.to_string());
            let note = Notification::warning(message).title(strings::SOME_HISTORY_NOT_IMPORTED);
            notify(window, note.autohide(false), cx);
        } else if self.imported > 0 {
            let message = strings::IMPORTED_THREADS.replace("{count}", &self.imported.to_string());
            notify(window, Notification::success(message), cx);
        }
        let route = match &self.landing {
            Some(project) => format!("/new?project={project}"),
            None => "/".to_owned(),
        };
        navigate(&route, cx);
    }
}

/// `WelcomeSection`: the label on the left, its rows on the right.
fn section(theme: &Theme, title: &'static str, narrow: bool, body: Div) -> Div {
    div()
        .flex()
        .when(narrow, |row| row.flex_col())
        .gap_x_10()
        .py_4()
        .border_b_1()
        .border_color(theme.colors.border.opacity(0.6))
        .child(
            div()
                .w(px(96.))
                .flex_shrink_0()
                .text_sm()
                .line_height(px(40.))
                .text_color(theme.colors.muted_foreground)
                .child(title),
        )
        .child(body.flex_1().min_w_0())
}

/// The icon column that names, checkboxes and steps share.
fn row_icon(theme: &Theme) -> Div {
    h_flex()
        .size_5()
        .flex_shrink_0()
        .justify_center()
        .text_color(theme.colors.muted_foreground)
}

fn note(theme: &Theme, message: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(message.into())
}

/// A checkbox that can also show that only some are picked.
fn check(theme: &Theme, id: impl Into<ElementId>, all: bool, some: bool) -> Stateful<Div> {
    let on = all || some;
    let mark = if all {
        IconName::Check
    } else {
        IconName::Minus
    };
    h_flex()
        .id(id)
        .size_4()
        .flex_shrink_0()
        .justify_center()
        .rounded(theme.sizes.radius_sm)
        .border_1()
        .border_color(if on {
            theme.colors.primary
        } else {
            theme.colors.input
        })
        .cursor_pointer()
        .when(on, |dot| {
            dot.bg(theme.colors.primary).child(
                Icon::new(mark)
                    .size(px(12.))
                    .text_color(theme.colors.primary_foreground),
            )
        })
}

/// The folder's parent, then its name, the parent giving way first.
fn path_text(theme: &Theme, path: &str) -> Div {
    let split = split_onboarding_project_path(path);
    h_flex()
        .min_w_0()
        .text_xs()
        .font_family(theme.typography.code_font_family.clone())
        .child(div().min_w_0().truncate().child(split.parent))
        .child(div().flex_shrink_0().child(split.name))
}

fn threads_label(count: u32) -> String {
    let word = if count == 1 {
        strings::ONE_THREAD
    } else {
        strings::THREADS
    };
    word.replace("{count}", &count.to_string())
}

impl WelcomeView {
    fn action(
        &self,
        provider: &ProviderInfo,
        state: ProviderState,
        can_manage: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = provider.instance_id.clone();
        let button = |label: &'static str| {
            Button::new(format!("agent-{id}"))
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
        };
        if state == ProviderState::Disabled {
            let provider = provider.clone();
            return button(strings::TURN_ON)
                .disabled(!can_manage)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.turn_on(&provider, window, cx);
                }));
        }
        let label = if is_broken_version(provider) {
            strings::UPDATE
        } else if codex_needs_setup(provider) {
            strings::SET_UP
        } else {
            match state {
                ProviderState::SignIn => strings::SIGN_IN,
                ProviderState::Attention => strings::DETAILS,
                ProviderState::Install => strings::INSTALL,
                _ => strings::SET_UP,
            }
        };
        // Installing and signing in happen in the provider's settings.
        let route = format!("/settings/providers?instanceId={id}");
        button(label).on_click(cx.listener(move |_, _, _, cx| navigate(&route, cx)))
    }

    /// `AgentRow`; `compact` is a row of the "Add more agents" grid.
    fn agent_row(
        &self,
        theme: &Theme,
        provider: &ProviderInfo,
        compact: bool,
        can_manage: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = welcome_agent_state(provider);
        let detail = match state {
            ProviderState::Install => Some(strings::NOT_INSTALLED.to_owned()),
            ProviderState::Ready | ProviderState::Checking => None,
            _ if compact => None,
            ProviderState::Attention => Some(
                self.seen
                    .message(&provider.instance_id)
                    .unwrap_or_else(|| headline(provider).to_owned()),
            ),
            _ => Some(headline(provider).to_owned()),
        };
        let trailing = match state {
            ProviderState::Ready => h_flex()
                .gap_1p5()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.success_foreground)
                .child(Icon::new(IconName::Check).size(px(14.)))
                .child(strings::READY)
                .into_any_element(),
            ProviderState::Checking => note(theme, strings::CHECKING).into_any_element(),
            _ => self
                .action(provider, state, can_manage, cx)
                .into_any_element(),
        };
        h_flex()
            .gap_3()
            .min_h(px(if compact { 36. } else { 40. }))
            .when(!compact, |row| row.py_1())
            .child(
                row_icon(theme).child(match BrandIcon::of(&provider.driver) {
                    Some(mark) => mark
                        .size(px(if compact { 16. } else { 18. }))
                        .into_any_element(),
                    None => Icon::new(IconName::Bot)
                        .size(px(if compact { 16. } else { 18. }))
                        .into_any_element(),
                }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .when(!compact, |name| name.font_weight(FontWeight::MEDIUM))
                            .child(provider.name.clone()),
                    )
                    .children(
                        detail.map(|detail| note(theme, detail).line_clamp(2).text_ellipsis()),
                    ),
            )
            .child(div().flex_shrink_0().child(trailing))
    }

    fn agents(&self, theme: &Theme, narrow: bool, cx: &mut Context<Self>) -> Div {
        let agents = group_welcome_agents(&self.seen.providers());
        let can_manage = self.fixed.is_some() || holds(cx, PROVIDERS_MANAGE);
        let none = agents.found.is_empty();
        let open = self.more.unwrap_or(false);
        let can_discover = self.fixed.is_some() || inference::can_discover(cx);
        let acp = providers::allows_registry(self.seen.value());
        let found: Vec<Div> = agents
            .found
            .iter()
            .map(|provider| self.agent_row(theme, provider, false, can_manage, cx))
            .collect();
        let more: Vec<Div> = if open {
            agents
                .available
                .iter()
                .map(|provider| self.agent_row(theme, provider, true, can_manage, cx))
                .collect()
        } else {
            Vec::new()
        };
        // A quiet preview of what the closed list holds.
        let logos = (!open).then(|| {
            let marks = agents.available.iter().take(6);
            let registry = acp.then_some("acpRegistry");
            h_flex().gap_2().opacity(0.6).children(
                marks
                    .map(|provider| provider.driver.as_str())
                    .chain(registry)
                    .filter_map(BrandIcon::of)
                    .map(|mark| mark.size(px(14.))),
            )
        });
        let trigger = h_flex()
            .id("welcome-more-agents")
            .w_full()
            .min_h_10()
            .gap_3()
            .cursor_pointer()
            .rounded(theme.sizes.radius_md)
            .child(row_icon(theme).child(Icon::new(IconName::Plus).size(px(16.))))
            .child(
                div()
                    .text_sm()
                    .when(!none, |label| {
                        label.text_color(theme.colors.muted_foreground)
                    })
                    .child(if none {
                        strings::SET_UP_AN_AGENT
                    } else {
                        strings::ADD_MORE_AGENTS
                    }),
            )
            .children(logos)
            .child(div().flex_1())
            .child(
                Icon::new(if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                })
                .size(px(16.))
                .text_color(theme.colors.muted_foreground),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.more = Some(!open);
                cx.notify();
            }));
        let local = can_discover.then(|| {
            h_flex()
                .min_h(px(36.))
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(theme.colors.muted_foreground)
                        .child(strings::LOCAL_MODELS_LEAD),
                )
                .child(
                    Button::new("welcome-local-model")
                        .label(strings::USE_LOCAL_MODEL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.use_local_model(window, cx);
                        })),
                )
        });
        let registry = (open && acp).then(|| {
            h_flex()
                .min_h(px(36.))
                .gap_3()
                .child(
                    row_icon(theme)
                        .children(BrandIcon::of("acpRegistry").map(|mark| mark.size(px(16.)))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(theme.colors.muted_foreground)
                        .child(strings::MORE_IN_REGISTRY),
                )
                .child(
                    Button::new("welcome-registry")
                        .label(strings::BROWSE)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(!can_manage)
                        .on_click(cx.listener(|this, _, _, cx| this.browse_registry(cx))),
                )
        });
        let grid = if narrow {
            v_flex()
        } else {
            div().grid().grid_cols(2).gap_x_8()
        };
        let body = v_flex()
            .children(local)
            .children(found)
            .when(agents.checking && none, |body| {
                body.child(
                    div()
                        .text_sm()
                        .line_height(px(40.))
                        .text_color(theme.colors.muted_foreground)
                        .child(strings::CHECKING_LABEL.replace("{label}", self.seen.label())),
                )
            })
            .when(!can_manage, |body| {
                body.child(note(theme, strings::CANNOT_MANAGE_AGENTS).pl_8())
            })
            .child(trigger)
            .child(grid.children(more))
            .children(registry);
        section(theme, strings::AGENTS, narrow, body)
    }

    fn candidate_row(
        &self,
        theme: &Theme,
        at: usize,
        candidate: &Candidate,
        label: Option<String>,
        nested: bool,
        checked: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = candidate.key();
        let hover = theme.colors.muted.opacity(0.4);
        let name = h_flex()
            .flex_1()
            .min_w_0()
            .gap_2()
            .children(label.clone().map(|label| {
                div()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(label)
            }))
            .child(
                path_text(theme, &candidate.path).when(label.is_some(), |path| {
                    path.text_color(theme.colors.muted_foreground)
                }),
            );
        h_flex()
            .id(("candidate", at))
            .gap_2p5()
            .px_2()
            .py_1p5()
            .when(nested, |row| row.pl_8())
            .rounded(theme.sizes.radius_md)
            .cursor_pointer()
            .hover(move |row| row.bg(hover))
            .child(check(theme, ("candidate-check", at), checked, false))
            .child(name)
            .child(note(theme, threads_label(candidate.thread_count)).flex_shrink_0())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_picked(std::slice::from_ref(&key), !checked, cx);
            }))
    }

    /// `ImportCandidateList`: by repository, then the other folders.
    fn candidate_list(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let picked: BTreeSet<String> = self.chosen().iter().map(Candidate::key).collect();
        let (groups, other) = group_onboarding_projects(self.candidates());
        let mut rows = Vec::new();
        let mut at = 0;
        let folders = (!other.is_empty()).then(|| {
            let count = if other.len() == 1 {
                strings::ONE_FOLDER
            } else {
                strings::FOLDERS
            };
            (
                "other".to_owned(),
                strings::OTHER_FOLDERS.to_owned(),
                count.replace("{count}", &other.len().to_string()),
                other,
                false,
            )
        });
        let groups = groups.into_iter().map(|group| {
            let meta = threads_label(group.thread_count);
            (group.key, group.label, meta, group.candidates, true)
        });
        for (key, label, meta, candidates, repository) in groups.chain(folders) {
            if repository && candidates.len() == 1 {
                for candidate in &candidates {
                    let checked = picked.contains(&candidate.key());
                    let label = Some(label.clone());
                    let row = self.candidate_row(theme, at, candidate, label, false, checked, cx);
                    rows.push(row.into_any_element());
                    at += 1;
                }
                continue;
            }
            let keys: Vec<String> = candidates.iter().map(Candidate::key).collect();
            let count = keys.iter().filter(|key| picked.contains(*key)).count();
            let all = count == keys.len();
            // Repositories start open, the other folders closed.
            let open = repository != self.toggled.contains(&key);
            let hover = theme.colors.muted.opacity(0.4);
            let chevron = if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            };
            let header = h_flex()
                .id(("group", at))
                .gap_2p5()
                .px_2()
                .py_1p5()
                .rounded(theme.sizes.radius_md)
                .hover(move |row| row.bg(hover))
                .child(
                    check(theme, ("group-check", at), all, count > 0).on_click(cx.listener(
                        move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_picked(&keys, !all, cx);
                        },
                    )),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .cursor_pointer()
                        .child(
                            Icon::new(chevron)
                                .size(px(14.))
                                .text_color(theme.colors.muted_foreground),
                        )
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_sm()
                                .when(repository, |name| name.font_weight(FontWeight::MEDIUM))
                                .child(label),
                        )
                        .child(note(theme, meta).flex_shrink_0()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.toggled.remove(&key) {
                        this.toggled.insert(key.clone());
                    }
                    cx.notify();
                }));
            rows.push(header.into_any_element());
            at += 1;
            if !open {
                continue;
            }
            for candidate in &candidates {
                let checked = picked.contains(&candidate.key());
                let row = self.candidate_row(theme, at, candidate, None, true, checked, cx);
                rows.push(row.into_any_element());
                at += 1;
            }
        }
        rows
    }

    fn projects(&self, theme: &Theme, narrow: bool, cx: &mut Context<Self>) -> Option<Div> {
        let body = match &self.scan {
            Scan::NotAsked => {
                let allowed = self.seen.history_allowed();
                let (text, button) = if allowed {
                    (
                        strings::HISTORY_IMPORT_PROMPT,
                        Button::new("welcome-scan")
                            .label(strings::SCAN_THIS_COMPUTER)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(|this, _, _, cx| this.start_scan(cx))),
                    )
                } else {
                    (
                        strings::HISTORY_IMPORT_OFF,
                        Button::new("welcome-history-settings")
                            .label(strings::OPEN_SETTINGS)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(|_, _, _, cx| {
                                navigate("/settings/maintenance", cx);
                            })),
                    )
                };
                v_flex().child(
                    h_flex()
                        .min_h_10()
                        .py_1()
                        .gap_4()
                        .child(note(theme, text).flex_1().min_w_0())
                        .child(button),
                )
            }
            Scan::Pending => v_flex().child(
                div()
                    .text_sm()
                    .line_height(px(40.))
                    .text_color(theme.colors.muted_foreground)
                    .child(strings::LOOKING_FOR_PROJECTS.replace("{sources}", strings::SOURCES)),
            ),
            Scan::Failed(error) => v_flex().child(
                h_flex()
                    .min_h_10()
                    .gap_3()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(
                        div()
                            .flex_1()
                            .child(strings::COULD_NOT_CHECK_PROJECTS.replace("{error}", error)),
                    )
                    .child(
                        Button::new("welcome-scan-again")
                            .label(strings::RETRY)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _, _, cx| this.start_scan(cx))),
                    ),
            ),
            Scan::Loaded {
                candidates,
                truncated,
            } => {
                if candidates.is_empty() && !truncated {
                    return None;
                }
                let limit = truncated.then(|| note(theme, strings::SCAN_LIMIT).pl_8());
                if candidates.is_empty() {
                    v_flex().py_2().children(limit)
                } else {
                    self.found_projects(theme, cx).children(limit)
                }
            }
        };
        Some(section(theme, strings::PROJECTS, narrow, body))
    }

    fn found_projects(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let total = self.candidates().len();
        let chosen = self.chosen();
        let count = chosen.len();
        let allowed = self.fixed.is_some() || holds(cx, ORCHESTRATION_OPERATE);
        let defaults = default_keys(self.candidates(), &self.seen.projects, now_ms());
        let as_default =
            count == defaults.len() && chosen.iter().all(|it| defaults.contains(&it.key()));
        let partial = count > 0 && count < total && !as_default;
        let title = match count {
            0 => strings::IMPORT_PROJECTS.to_owned(),
            1 => strings::IMPORT_ONE_PROJECT.replace("{count}", "1"),
            _ => strings::IMPORT_COUNT_PROJECTS.replace("{count}", &count.to_string()),
        };
        let review = if self.reviewing {
            strings::HIDE.to_owned()
        } else {
            strings::REVIEW_ALL.replace("{count}", &total.to_string())
        };
        let header = h_flex()
            .min_h_10()
            .py_1()
            .gap_3()
            .child(row_icon(theme).child(
                check(theme, "welcome-import-all", count > 0 && !partial, partial).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if !allowed {
                            return;
                        }
                        let keys = if count > 0 {
                            BTreeSet::new()
                        } else {
                            defaults.clone()
                        };
                        this.pick(keys, cx);
                    }),
                ),
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                    .child(note(
                        theme,
                        strings::FROM_HISTORY.replace("{sources}", strings::SOURCES),
                    )),
            )
            .when(allowed, |header| {
                header.child(
                    Button::new("welcome-review")
                        .label(review)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reviewing = !this.reviewing;
                            cx.notify();
                        })),
                )
            });
        let list = (self.reviewing && allowed).then(|| {
            let selected = strings::SELECTED_OF_TOTAL
                .replace("{selected}", &count.to_string())
                .replace("{total}", &total.to_string());
            let small = |id: &'static str, label: &'static str| {
                Button::new(id)
                    .label(label)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
            };
            v_flex()
                .mt_1()
                .child(
                    h_flex()
                        .px_2()
                        .gap_1()
                        .child(note(theme, selected).flex_1())
                        .child(
                            small("welcome-select-all", strings::SELECT_ALL)
                                .disabled(count == total)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let keys =
                                        this.candidates().iter().map(Candidate::key).collect();
                                    this.pick(keys, cx);
                                })),
                        )
                        .child(
                            small("welcome-select-none", strings::SELECT_NONE)
                                .disabled(count == 0)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pick(BTreeSet::new(), cx);
                                })),
                        ),
                )
                .child(
                    v_flex()
                        .id("welcome-candidates")
                        .mt_1()
                        .gap_0p5()
                        .max_h(px(320.))
                        .overflow_y_scroll()
                        .children(self.candidate_list(theme, cx)),
                )
        });
        v_flex()
            .child(header)
            .children(list)
            .when(!allowed, |body| {
                body.child(
                    div()
                        .pl_8()
                        .pt_1()
                        .text_sm()
                        .text_color(theme.colors.error_foreground)
                        .child(strings::IMPORT_PERMISSION),
                )
            })
    }

    fn footer(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let ready = group_welcome_agents(&self.seen.providers()).ready_count > 0;
        let chosen = self.chosen();
        let new = chosen
            .iter()
            .filter(|it| is_new_onboarding_project(&self.seen.projects, &it.environment_id, it))
            .count();
        let label = match (self.importing, new) {
            (true, _) if chosen.is_empty() => strings::STARTING.to_owned(),
            (true, _) => strings::IMPORTING.to_owned(),
            (false, 1) => strings::IMPORT_PROJECT_AND_START.replace("{count}", "1"),
            (false, 0) if !chosen.is_empty() => strings::IMPORT_THREADS_AND_START.to_owned(),
            (false, 0) => strings::START.to_owned(),
            (false, many) => {
                strings::IMPORT_PROJECTS_AND_START.replace("{count}", &many.to_string())
            }
        };
        let skip = (!ready).then(|| {
            Button::new("welcome-start-without")
                .label(strings::START_WITHOUT_AGENT)
                .variant(ButtonVariant::GhostMuted)
                .disabled(self.importing)
                .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)))
        });
        h_flex()
            .mt_6()
            .flex_wrap()
            .justify_between()
            .gap_3()
            .child(div().children(skip))
            .child(
                h_flex()
                    .gap_3()
                    .when(!ready, |row| {
                        row.child(note(theme, strings::SET_UP_ONE_AGENT))
                    })
                    .child(
                        Button::new("welcome-start")
                            .label(label)
                            .disabled(!ready || self.importing)
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
    }
}

impl Render for WelcomeView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let narrow = window.viewport_size().width < px(640.);
        let heading = v_flex()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(strings::WELCOME_TO_ORTES),
            )
            .child(
                h_flex()
                    .mt_1p5()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .map(|line| match self.seen.config {
                        Some(_) => {
                            let (before, after) = strings::SETTING_UP
                                .split_once("{label}")
                                .unwrap_or((strings::SETTING_UP, ""));
                            let name = div()
                                .text_color(theme.colors.foreground)
                                .child(self.seen.label().to_owned());
                            // A flex row drops the space at the end of a text.
                            line.child(before.trim_end())
                                .child(name.ml_1())
                                .child(after)
                        }
                        None => line.child(strings::STILL_CONNECTING),
                    }),
            );
        let mut page = v_flex()
            .w_full()
            .max_w(px(768.))
            .px_6()
            .pt(px(if narrow { 48. } else { 80. }))
            .pb_8()
            .child(heading);
        if self.seen.config.is_some() {
            let bands = v_flex()
                .mt_10()
                .border_t_1()
                .border_color(theme.colors.border.opacity(0.6))
                .child(self.agents(&theme, narrow, cx))
                .children(self.projects(&theme, narrow, cx));
            page = page.child(bands).child(self.footer(&theme, cx));
        }
        div()
            .id("welcome")
            .size_full()
            .overflow_y_scroll()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(h_flex().w_full().justify_center().items_start().child(page))
            .children(self.local.as_ref().map(|(dialog, _)| dialog.clone()))
            .children(self.registry.as_ref().map(|(dialog, _)| dialog.clone()))
    }
}
