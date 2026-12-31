//! The page of `MarketplacePage.tsx` and `MarketplaceItemCard.tsx`, fed by the server.

use std::collections::{HashMap, VecDeque};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::strings as s;
use super::{
    CatalogLoad, Category, Connection, Health, InstallScope, Installation, Intent, Machine,
    MarketplaceItem, MarketplaceMutations, Mutation, ScreenState, Section, Sort, UiAction,
    activate_intent, agent_template_dependencies, all_tags, apply_ui, installed_scope_label,
    marketplace_agent_options, marketplace_project_options, marketplace_reach,
    marketplace_scope_applies, marketplace_scope_enforced, missing_agent_template_dependencies,
    open_uninstall, search_suggestions, server, status_label,
};
use crate::data::ORCHESTRATION_OPERATE;
use crate::live::commands::{Question, ask, holds, notify, notify_failure, reason};
use crate::live::{self, Live};
use crate::screens::settings::skills::SkillsScreen;
use crate::shell::Kept;
use crate::theme::Theme;
use crate::ui::Control as _;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, Dialog, Empty,
    EmptyMediaVariant, InputField, Spinner, Switch,
};

/// Collects the calls `apply_ui` asks for, to send them afterwards.
#[derive(Default)]
struct Calls(Vec<Mutation>);

impl MarketplaceMutations for Calls {
    fn reload(&mut self) {
        self.0.push(Mutation::Reload);
    }
    fn select_environment(&mut self, environment_id: &str) {
        self.0
            .push(Mutation::SelectEnvironment(environment_id.to_owned()));
    }
    fn install(&mut self, mutation: &Mutation) {
        self.0.push(mutation.clone());
    }
    fn configure(&mut self, mutation: &Mutation) {
        self.0.push(mutation.clone());
    }
    fn uninstall(&mut self, item_id: &str) {
        self.0.push(Mutation::Uninstall {
            item_id: item_id.to_owned(),
        });
    }
    fn set_enabled(&mut self, item_id: &str, enabled: bool) {
        self.0.push(Mutation::SetEnabled {
            item_id: item_id.to_owned(),
            enabled,
        });
    }
    fn test(&mut self, item_id: &str) {
        self.0.push(Mutation::Test {
            item_id: item_id.to_owned(),
        });
    }
    fn update(&mut self, item_id: &str) {
        self.0.push(Mutation::Update {
            item_id: item_id.to_owned(),
        });
    }
    fn set_tool_enabled(&mut self, item_id: &str, tool: &str, enabled: bool) {
        self.0.push(Mutation::SetToolEnabled {
            item_id: item_id.to_owned(),
            tool: tool.to_owned(),
            enabled,
        });
    }
    fn install_dependencies(&mut self, item_id: &str, dependency_ids: &[String]) {
        self.0.push(Mutation::InstallDependencies {
            item_id: item_id.to_owned(),
            dependency_ids: dependency_ids.to_vec(),
        });
    }
}

/// What a recorded picture shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Picture {
    Catalog,
    Detail,
    Install,
}

pub struct MarketplaceView {
    state: ScreenState,
    /// The last snapshot as sent, for what the state does not keep.
    snapshot: Value,
    search: Entity<InputState>,
    credentials: Vec<(String, Entity<InputState>)>,
    focus: FocusHandle,
    window: AnyWindowHandle,
    recorded: bool,
    /// The library under Installed, made when that section is first shown.
    library: Option<Entity<SkillsScreen>>,
    _watch: Vec<Subscription>,
    _credential_watch: Vec<Subscription>,
    _follow: Option<Task<()>>,
}

impl MarketplaceView {
    fn build(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(s::SEARCH_MARKETPLACE));
        let typed = cx.subscribe_in(
            &search,
            window,
            |this, search, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = search.read(cx).value().to_string();
                    this.act(UiAction::SetQuery(query), window, cx);
                }
            },
        );
        Self {
            state: ScreenState::loading(),
            snapshot: Value::Null,
            search,
            credentials: Vec::new(),
            focus: cx.focus_handle(),
            window: window.window_handle(),
            recorded: false,
            library: None,
            _watch: vec![typed],
            _credential_watch: Vec::new(),
            _follow: None,
        }
    }

    /// The page of the running app.
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::build(window, cx);
        this._watch
            .push(cx.observe_global::<Live>(|this, cx| this.sync(cx)));
        this.sync(cx);
        this
    }

    /// The page over a recorded snapshot, for pictures and tests.
    pub(super) fn recorded(
        data: &Value,
        picture: Picture,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(window, cx);
        this.recorded = true;
        this.state.catalog = CatalogLoad::Ready;
        this.read_context(&data["config"], &data["projects"]);
        this.show(data["snapshot"].clone());
        let id = data["picture"].as_str().unwrap_or_default().to_owned();
        match picture {
            Picture::Catalog => {}
            Picture::Detail => this.state.selected_id = Some(id),
            Picture::Install => this.act(UiAction::OpenInstall(id), window, cx),
        }
        this
    }

    fn read_context(&mut self, config: &Value, projects: &Value) {
        let environment = &config["environment"];
        let id = environment["environmentId"].as_str().map(str::to_owned);
        self.state.machines = id
            .iter()
            .map(|id| Machine {
                id: id.clone(),
                label: environment["label"].as_str().unwrap_or(id).to_owned(),
            })
            .collect();
        let Some(id) = id else {
            return;
        };
        self.state.primary_environment = Some(id.clone());
        self.state.projects = projects
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|project| {
                let title = project["title"].as_str().unwrap_or_default();
                Some((
                    project["id"].as_str()?.to_owned(),
                    title.to_owned(),
                    id.clone(),
                ))
            })
            .collect();
        let providers = config["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|provider| {
                Some((
                    provider["instanceId"].as_str()?.to_owned(),
                    provider["displayName"].as_str().map(str::to_owned),
                ))
            })
            .collect();
        self.state.providers = HashMap::from([(id, providers)]);
    }

    fn show(&mut self, snapshot: Value) {
        self.state.items = server::items(&snapshot);
        self.state.catalog = CatalogLoad::Ready;
        self.snapshot = snapshot;
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let live = Live::get(cx);
        let config = live.and_then(Live::server_config);
        let projects: Vec<Value> = live
            .and_then(Live::shell)
            .and_then(|shell| {
                shell.snapshot.as_ref().map(|snapshot| {
                    snapshot
                        .projects
                        .iter()
                        .map(|row| json!({ "id": row.id(), "title": row.str("title") }))
                        .collect()
                })
            })
            .unwrap_or_default();
        self.state.connection = Connection::Connected {
            can_operate: holds(cx, ORCHESTRATION_OPERATE),
        };
        let Some(config) = config else {
            cx.notify();
            return;
        };
        self.read_context(&config, &json!(projects));
        if self._follow.is_none() {
            self.load(cx);
            self._follow = Some(live::follow(
                cx,
                "marketplace.subscribe",
                json!({}),
                |this, snapshot, cx| {
                    if this.snapshot != snapshot
                        && let Some(library) = &this.library
                    {
                        library.update(cx, SkillsScreen::rescan);
                    }
                    this.show(snapshot);
                    cx.notify();
                },
                |_, _, _| {},
            ));
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.state.catalog = CatalogLoad::Loading;
        live::call(cx, "marketplace.list", json!({}), |this, result, cx| {
            match result {
                Ok(snapshot) => this.show(snapshot),
                Err(error) => this.state.catalog = CatalogLoad::Failed(reason(&error)),
            }
            cx.notify();
        });
    }

    fn library(&mut self, cx: &mut Context<Self>) -> Entity<SkillsScreen> {
        let recorded = self.recorded;
        self.library
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    if recorded {
                        SkillsScreen::recorded(cx).embedded()
                    } else {
                        SkillsScreen::new(cx).embedded()
                    }
                })
            })
            .clone()
    }

    fn environment_label(&self) -> Option<String> {
        let id = self.state.environment_id()?;
        let machine = self.state.machines.iter().find(|machine| machine.id == id);
        machine.map(|machine| machine.label.clone())
    }

    fn item(&self, item_id: &str) -> Option<MarketplaceItem> {
        self.state
            .items
            .iter()
            .find(|item| item.id == item_id)
            .cloned()
    }

    fn toast(&self, note: Notification, title: &'static str, cx: &mut Context<Self>) {
        notify(self.window, note.title(title), cx);
    }

    fn succeeded(&self, title: &'static str, text: String, cx: &mut Context<Self>) {
        self.toast(Notification::success(text), title, cx);
    }

    fn busy(&mut self, item_id: &str, busy: bool, cx: &mut Context<Self>) {
        if busy {
            self.state.busy_ids.insert(item_id.to_owned());
        } else {
            self.state.busy_ids.remove(item_id);
        }
        cx.notify();
    }

    /// Applies an action of the page and sends what it asks for.
    fn act(&mut self, action: UiAction, window: &mut Window, cx: &mut Context<Self>) {
        let opens = matches!(action, UiAction::OpenInstall(_));
        let mut calls = Calls::default();
        apply_ui(&mut self.state, action, &mut calls);
        if opens {
            self.open_credentials(window, cx);
        }
        for mutation in calls.0 {
            self.send(mutation, cx);
        }
        cx.notify();
    }

    /// One field for each credential of the item being installed.
    fn open_credentials(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.credentials.clear();
        self._credential_watch.clear();
        let Some(target) = self.state.install_target().cloned() else {
            return;
        };
        let configured = target
            .installation
            .as_ref()
            .map(|it| it.configured_credential_keys.clone())
            .unwrap_or_default();
        for field in &target.credential_fields {
            let (secret, placeholder) = server::field_entry(&self.snapshot, &target.id, &field.key);
            let placeholder = if configured.contains(&field.key) {
                s::LEAVE_BLANK.to_owned()
            } else {
                placeholder.unwrap_or_default()
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(secret)
            });
            let key = field.key.clone();
            let watch = cx.subscribe_in(
                &input,
                window,
                move |this, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = input.read(cx).value().to_string();
                        this.act(UiAction::SetCredential(key.clone(), value), window, cx);
                    }
                },
            );
            self._credential_watch.push(watch);
            self.credentials.push((field.key.clone(), input));
        }
    }

    fn send(&mut self, mutation: Mutation, cx: &mut Context<Self>) {
        match mutation {
            Mutation::Reload => self.load(cx),
            // The app holds one server.
            Mutation::SelectEnvironment(_) => {}
            Mutation::Install {
                item_id,
                scope,
                project_ids,
                agent_ids,
                credentials,
                ..
            } => {
                let input =
                    server::install_input(&item_id, scope, &project_ids, &agent_ids, &credentials);
                live::call(cx, "marketplace.install", input, move |this, result, cx| {
                    match result {
                        Ok(snapshot) => this.installed(&item_id, snapshot, cx),
                        Err(error) => this.install_failed(&item_id, reason(&error), cx),
                    }
                    cx.notify();
                });
            }
            Mutation::Configure {
                item_id,
                scope,
                project_ids,
                agent_ids,
                credentials,
                cleared,
            } => {
                let assignment = server::assignment(&item_id, scope, &project_ids, &agent_ids);
                let entries = server::credential_entries(&credentials, &cleared);
                if entries.is_empty() {
                    self.assign(item_id, assignment, cx);
                    return;
                }
                let input = json!({
                    "itemId": item_id,
                    "configuration": [],
                    "credentials": entries,
                });
                live::call(
                    cx,
                    "marketplace.configure",
                    input,
                    move |this, result, cx| {
                        match result {
                            Ok(snapshot) => {
                                this.show(snapshot);
                                this.assign(item_id, assignment, cx);
                            }
                            Err(error) => this.install_failed(&item_id, reason(&error), cx),
                        }
                        cx.notify();
                    },
                );
            }
            Mutation::Uninstall { item_id } => {
                let name = self
                    .item(&item_id)
                    .map(|item| item.name)
                    .unwrap_or_default();
                let input = json!({ "itemId": item_id });
                self.change(
                    &item_id,
                    "marketplace.uninstall",
                    input,
                    cx,
                    move |this, cx| {
                        this.state.selected_id = None;
                        this.succeeded(s::UNINSTALLED, name, cx);
                    },
                    s::UNINSTALL_FAILED,
                );
            }
            Mutation::SetEnabled { item_id, enabled } => {
                let name = self
                    .item(&item_id)
                    .map(|item| item.name)
                    .unwrap_or_default();
                let input = json!({ "itemId": item_id, "enabled": enabled });
                let title = if enabled { s::ENABLED } else { s::DISABLED };
                self.change(
                    &item_id,
                    "marketplace.setEnabled",
                    input,
                    cx,
                    move |this, cx| {
                        this.succeeded(title, name, cx);
                    },
                    s::COULD_NOT_CHANGE_STATUS,
                );
            }
            Mutation::Update { item_id } => {
                let name = self
                    .item(&item_id)
                    .map(|item| item.name)
                    .unwrap_or_default();
                let input = json!({ "itemId": item_id });
                self.change(
                    &item_id,
                    "marketplace.update",
                    input,
                    cx,
                    move |this, cx| {
                        this.succeeded(s::UPDATED, name, cx);
                    },
                    s::UPDATE_FAILED,
                );
            }
            Mutation::SetToolEnabled {
                item_id,
                tool,
                enabled,
            } => {
                let input = json!({ "itemId": item_id, "toolName": tool, "enabled": enabled });
                self.change(
                    &item_id,
                    "marketplace.setTool",
                    input,
                    cx,
                    |_, _| {},
                    s::COULD_NOT_UPDATE_TOOL,
                );
            }
            Mutation::Test { item_id } => {
                self.busy(&item_id, true, cx);
                let input = json!({ "itemId": item_id });
                live::call(cx, "marketplace.test", input, move |this, result, cx| {
                    this.busy(&item_id, false, cx);
                    match result {
                        Ok(tested) => {
                            let mut snapshot = this.snapshot.clone();
                            server::apply_test(&mut snapshot, &item_id, &tested);
                            this.show(snapshot);
                            let text = tested["message"].as_str().unwrap_or(s::COMPLETED);
                            let note = if tested["health"] == "error" {
                                Notification::error(text.to_owned())
                            } else {
                                Notification::success(text.to_owned())
                            };
                            this.toast(note, s::CONNECTION_TEST, cx);
                        }
                        Err(error) => {
                            notify_failure(this.window, s::CONNECTION_TEST_FAILED, &error, cx);
                        }
                    }
                });
            }
            Mutation::InstallDependencies {
                item_id,
                dependency_ids,
            } => {
                let Some(item) = self.item(&item_id) else {
                    return;
                };
                let queue = missing_agent_template_dependencies(&item, &self.state.items)
                    .into_iter()
                    .filter(|it| dependency_ids.contains(&it.id))
                    .map(|it| (it.id, it.label))
                    .collect();
                self.busy(&item_id, true, cx);
                self.install_next(item_id, queue, Vec::new(), cx);
            }
        }
    }

    /// A call that answers with the new snapshot, with the item busy meanwhile.
    fn change(
        &mut self,
        item_id: &str,
        method: &'static str,
        input: Value,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        failed: &'static str,
    ) {
        self.busy(item_id, true, cx);
        let item_id = item_id.to_owned();
        live::call(cx, method, input, move |this, result, cx| {
            this.busy(&item_id, false, cx);
            match result {
                Ok(snapshot) => {
                    this.show(snapshot);
                    done(this, cx);
                }
                Err(error) => notify_failure(this.window, failed, &error, cx),
            }
        });
    }

    fn assign(&mut self, item_id: String, assignment: Value, cx: &mut Context<Self>) {
        live::call(
            cx,
            "marketplace.assign",
            assignment,
            move |this, result, cx| {
                match result {
                    Ok(snapshot) => {
                        this.show(snapshot);
                        this.close_install(&item_id);
                        let text = this
                            .environment_label()
                            .map_or_else(|| s::ASSIGNMENT_SAVED.to_owned(), |it| s::saved_on(&it));
                        this.succeeded(s::RESOURCE_UPDATED, text, cx);
                    }
                    Err(error) => this.install_failed(&item_id, reason(&error), cx),
                }
                cx.notify();
            },
        );
    }

    fn close_install(&mut self, item_id: &str) {
        if self.state.install_target_id.as_deref() == Some(item_id) {
            self.state.install_dialog = None;
            self.state.install_target_id = None;
        }
    }

    fn installed(&mut self, item_id: &str, snapshot: Value, cx: &mut Context<Self>) {
        self.show(snapshot);
        self.close_install(item_id);
        let Some(item) = self.item(item_id) else {
            return;
        };
        let machine = self.environment_label();
        let text = s::available_on(&item.name, machine.as_deref());
        self.succeeded(s::INSTALLED_TOAST, text, cx);
        // A template is only useful with the skills it names, so install them with it.
        let queue: VecDeque<(String, String)> =
            missing_agent_template_dependencies(&item, &self.state.items)
                .into_iter()
                .map(|it| (it.id, it.label))
                .collect();
        if !queue.is_empty() {
            self.busy(item_id, true, cx);
            self.install_next(item.id, queue, Vec::new(), cx);
        }
    }

    fn install_failed(&mut self, item_id: &str, message: String, cx: &mut Context<Self>) {
        self.toast(Notification::error(message.clone()), s::ACTION_FAILED, cx);
        if self.state.install_target_id.as_deref() == Some(item_id)
            && let Some(dialog) = &mut self.state.install_dialog
        {
            dialog.submitting = false;
            dialog.error = Some(message);
        }
    }

    /// Installs a template's missing resources one after the other, then reports them together.
    fn install_next(
        &mut self,
        item_id: String,
        mut queue: VecDeque<(String, String)>,
        mut results: Vec<(String, Option<String>)>,
        cx: &mut Context<Self>,
    ) {
        while let Some((id, label)) = queue.pop_front() {
            if self.item(&id).is_none() {
                results.push((label, Some(s::NOT_IN_CATALOG.to_owned())));
                continue;
            }
            let input = server::install_input(&id, InstallScope::Global, &[], &[], &HashMap::new());
            live::call(cx, "marketplace.install", input, move |this, result, cx| {
                match result {
                    Ok(snapshot) => {
                        this.show(snapshot);
                        results.push((label, None));
                    }
                    Err(error) => results.push((label, Some(reason(&error)))),
                }
                this.install_next(item_id, queue, results, cx);
            });
            return;
        }
        self.busy(&item_id, false, cx);
        let toast = super::dependency_install_toast(&results);
        let text = toast.description.unwrap_or_default();
        let note = if toast.error {
            Notification::error(text)
        } else {
            Notification::success(text)
        };
        notify(self.window, note.title(toast.title), cx);
    }

    /// A call from a control of the page, checked for permission again.
    fn send_if_allowed(&mut self, mutation: Mutation, cx: &mut Context<Self>) {
        let mut calls = Calls::default();
        super::dispatch(&self.state, mutation, &mut calls);
        for mutation in calls.0 {
            self.send(mutation, cx);
        }
    }

    /// Asks before uninstalling, in the web app's words.
    fn ask_uninstall(&mut self, item_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        open_uninstall(&mut self.state, item_id);
        let Some(item) = self
            .state
            .pending_uninstall
            .take()
            .and_then(|id| self.item(&id))
        else {
            return;
        };
        let view = cx.weak_entity();
        let question = Question {
            title: s::uninstall_confirm(&item.name).into(),
            description: SharedString::default(),
            confirm: "Confirm".into(),
            destructive: true,
        };
        ask(window, cx, question, move |window, cx| {
            let id = item.id.clone();
            let _ = view.update(cx, |this, cx| {
                this.state.pending_uninstall = Some(id);
                this.act(UiAction::ConfirmUninstall, window, cx);
            });
        });
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = self.state.install_dialog.is_some() || self.state.selected_id.is_some();
        if event.keystroke.key == "escape" && dialog {
            let mut calls = Calls::default();
            activate_intent(&mut self.state, Intent::Close, &mut calls);
            self.focus.focus(window, cx);
            cx.stop_propagation();
            cx.notify();
        }
    }
}

mod draw;

impl Kept for MarketplaceView {
    fn revisit(&mut self, cx: &mut Context<Self>) {
        if self.recorded || self._follow.is_none() {
            return;
        }
        // Behind the list held: it says neither that it loads nor that it failed to.
        live::call(cx, "marketplace.list", json!({}), |this, result, cx| {
            if let Ok(snapshot) = result {
                this.show(snapshot);
                cx.notify();
            }
        });
    }
}

impl Render for MarketplaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window = window.window_handle();
        self.page(window, cx)
    }
}

fn status_variant(installation: &Installation) -> BadgeVariant {
    if !installation.enabled {
        return BadgeVariant::Secondary;
    }
    match installation.health {
        Health::Connected => BadgeVariant::Success,
        Health::NeedsSetup => BadgeVariant::Warning,
        Health::Error => BadgeVariant::Destructive,
        Health::Ready => BadgeVariant::Info,
        Health::Disabled | Health::Unknown => BadgeVariant::Secondary,
    }
}
