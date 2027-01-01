//! Adding a project: `AddProjectDialog.tsx`, the add-project views of `CommandPalette.tsx` and
//! `ProjectCloneToastCoordinator.tsx`, as one dialog. It browses the servers' folders like the web
//! app in a browser, and offers the hosts of `~/.ssh` like the desktop app.

pub mod clones;
pub mod model;
pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::locale_compare::locale_compare;
use ortres_shared::ssh_hosts::{SshHost, discover_ssh_hosts};
use serde_json::{Value, json};

use crate::data::{Environment, ORCHESTRATION_OPERATE, PermissionStatus, SOURCE_CONTROL_WRITE};
use crate::live::commands::{new_id, notify, notify_failure, now_ms, reason};
use crate::live::ssh::{self, SshTarget};
use crate::live::{self, Live, LiveError};
use crate::screens::snooze::iso_from_ms;
use crate::screens::thread::git::machine::{self, Known};
use crate::shell::sidebar::encode;
use crate::shell::{Shell, navigate, render_placeholder};
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;

use model::Host;

pub const SCREEN_ID: &str = "U7";
pub const IMPLEMENTED: bool = true;

/// The dialog has no page of its own; [`open`] shows it over the page the user is on.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    render_placeholder(shell, window, cx)
}

/// Where the dialog starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Start {
    /// Where the project is, as "New project" and "Add project" of the web app.
    Machine,
    /// The folders of the page's own server.
    Folder,
    /// The list of sources, as the palette's "Clone repository".
    Sources,
    /// The name of a new repository, as the palette's "New project".
    New,
}

type Added = Box<dyn Fn(&str, &mut App)>;

pub fn open(start: Start, window: &mut Window, cx: &mut App) {
    show(start, None, window, cx);
}

/// Adds a folder of the server; `added` gets the project instead of a new thread opening in it.
pub fn open_for(added: impl Fn(&str, &mut App) + 'static, window: &mut Window, cx: &mut App) {
    show(Start::Folder, Some(Box::new(added)), window, cx);
}

fn show(start: Start, added: Option<Added>, window: &mut Window, cx: &mut App) {
    clones::watch(window, cx);
    let body = cx.new(|cx| {
        let mut dialog = AddProjectDialog::new(window, cx);
        dialog.added = added;
        dialog.connect(cx);
        match start {
            Start::Machine => dialog.show(Step::Machine, window, cx),
            Start::Folder => dialog.show(Step::Folder, window, cx),
            Start::Sources => dialog.show(Step::Sources, window, cx),
            Start::New => dialog.show(Step::New, window, cx),
        }
        dialog
    });
    open_with_content(window, cx, move |dialog, _, cx| {
        let theme = Theme::installed(cx);
        // The palette's views have no close button.
        let close = matches!(
            body.read(cx).step,
            Step::Machine | Step::Connecting(_) | Step::Folder
        );
        dialog
            .w(px(576.))
            .p_0()
            .rounded(theme.sizes.radius_2xl)
            .bg(theme.colors.popover)
            .close_button(close)
            .child(body.clone())
    });
}

/// [`open`] for a caller without the window at hand.
pub fn request(start: Start, cx: &mut App) {
    cx.defer(move |cx| {
        if let Some(window) = crate::shell::window(cx) {
            let _ = window.update(cx, |_, window, cx| open(start, window, cx));
        }
    });
}

/// The steps the picture run draws.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Picture {
    Machine,
    Folder,
    Browse,
    Repository,
    Sources,
    Destination,
    New,
}

/// The dialog's body on the data recorded in this folder, asking no server.
pub fn recorded(picture: Picture, window: &mut Window, cx: &mut App) -> AnyView {
    let data: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null);
    let dialog = cx.new(|cx| {
        let mut dialog = AddProjectDialog::new(window, cx);
        dialog.recorded = true;
        dialog.connected = true;
        dialog.config = data.get("config").cloned().map(Arc::new);
        dialog.discovery = data.get("discovery").cloned();
        let step = match picture {
            Picture::Machine => Step::Machine,
            Picture::Folder => Step::Folder,
            Picture::Browse => Step::Browse,
            Picture::Repository => Step::Repository(Some("github")),
            Picture::Sources => Step::Sources,
            Picture::New => Step::New,
            Picture::Destination => {
                let url = "https://github.com/octo/website.git".to_owned();
                let web = "https://github.com/octo/website".to_owned();
                let title = "octo/website".to_owned();
                Step::Destination(Box::new(picked(
                    Some("github"),
                    title,
                    url,
                    web,
                    "~/",
                    false,
                )))
            }
        };
        dialog.show(step, window, cx);
        if let Some(listing) = data.get("listing") {
            let directory = dialog.directory(cx).unwrap_or_default();
            dialog.listing = Some(parse_listing(directory, listing));
        }
        if picture == Picture::New {
            dialog.set_value("My site", window, cx);
        }
        dialog
    });
    dialog.into()
}

#[derive(Clone, PartialEq)]
enum Step {
    Machine,
    /// A host of `~/.ssh` that was picked.
    Connecting(SshTarget),
    /// The dialog's folder list.
    Folder,
    Sources,
    /// The palette's "Local folder".
    Browse,
    /// Naming the repository to clone; `None` takes a URL.
    Repository(Option<&'static str>),
    Destination(Box<Picked>),
    New,
}

/// The repository to clone, while its destination is chosen.
#[derive(Clone, PartialEq)]
struct Picked {
    host: Option<&'static str>,
    title: String,
    url: String,
    web_url: String,
    /// The clone's own folder, which stays at the end of the destination.
    leaf: String,
}

#[derive(Clone, Default)]
struct Listing {
    /// The folder that was asked for.
    directory: String,
    /// The same folder as the server names it, with `~` expanded.
    parent: String,
    entries: Vec<(SharedString, String)>,
}

pub struct AddProjectDialog {
    step: Step,
    /// The environment picked on the first step; `None` is the one of the page.
    environment: Option<String>,
    input: Entity<InputState>,
    /// The server's `subscribeServerConfig` value.
    config: Option<Arc<Value>>,
    connected: bool,
    listing: Option<Listing>,
    listing_error: Option<String>,
    /// The folder whose answer is still on its way.
    asked: Option<String>,
    highlight: Option<usize>,
    discovery: Option<Value>,
    publish: bool,
    publish_kind: Option<&'static str>,
    busy: bool,
    /// Who takes the project; `None` opens a new thread in it.
    added: Option<Added>,
    /// The hosts of `~/.ssh`, also those that are saved already.
    hosts: Vec<SshHost>,
    /// Why the host picked last could not be reached.
    ssh_error: Option<String>,
    /// The connection being made; letting go of it stops it.
    connecting: Option<Task<()>>,
    /// Recorded data for pictures, which asks no server.
    recorded: bool,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    window: AnyWindowHandle,
    _input: Subscription,
}

fn text<'a>(value: Option<&'a Value>, path: &str) -> Option<&'a str> {
    value?.pointer(path)?.as_str()
}

fn parse_listing(directory: String, answer: &Value) -> Listing {
    let entries = answer.get("entries").and_then(Value::as_array);
    Listing {
        directory,
        parent: text(Some(answer), "/parentPath")
            .unwrap_or_default()
            .to_owned(),
        entries: entries
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let name = entry.get("name")?.as_str()?.to_owned();
                let path = entry.get("fullPath")?.as_str()?.to_owned();
                Some((name.into(), path))
            })
            .collect(),
    }
}

impl AddProjectDialog {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = input_state(window, cx, "");
        let typed = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => this.typed(cx),
            InputEvent::PressEnter { secondary, .. } => this.enter(*secondary, window, cx),
            InputEvent::Focus | InputEvent::Blur => {}
        });
        Self {
            step: Step::Machine,
            environment: None,
            input,
            config: None,
            connected: false,
            listing: None,
            listing_error: None,
            asked: None,
            highlight: None,
            discovery: None,
            publish: false,
            publish_kind: None,
            busy: false,
            added: None,
            hosts: Vec::new(),
            ssh_error: None,
            connecting: None,
            recorded: false,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            window: window.window_handle(),
            _input: typed,
        }
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        cx.observe_global::<Live>(|this, cx| this.read_server(cx))
            .detach();
        self.read_server(cx);
        self.discover(cx);
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        let asked = self.environment.clone();
        live::call_in(
            cx,
            asked.clone(),
            "server.discoverSourceControl",
            json!({}),
            move |this, answer, cx| {
                // Another machine was picked in the meantime.
                if this.environment == asked {
                    this.discovery = Some(answer.unwrap_or(Value::Null));
                    cx.notify();
                }
            },
        );
    }

    /// The environment the project goes to.
    fn target(&self, cx: &App) -> Option<Arc<Environment>> {
        let data = Live::get(cx).and_then(Live::data)?;
        data.environment(self.environment.as_deref()).ok()
    }

    fn holds(&self, scope: &str, cx: &App) -> bool {
        match self.target(cx).map(|it| it.permission_status()) {
            Some(PermissionStatus::Granted(held)) => held.iter().any(|held| held == scope),
            Some(PermissionStatus::Unknown) => true,
            None => false,
        }
    }

    /// The environments to choose from, the own computer first.
    fn machines(&self, cx: &App) -> Vec<Known> {
        let recorded = || Known {
            id: crate::data::LOCAL_ENVIRONMENT.to_owned(),
            label: self.label().to_owned(),
            primary: true,
            connected: self.connected,
            config: self.config.clone(),
            projects: Vec::new(),
        };
        let Some(live) = Live::get(cx).filter(|live| !self.recorded && live.data().is_some())
        else {
            return vec![recorded()];
        };
        let mut machines = machine::known(live);
        if self.added.is_some() {
            // The caller takes the project on the page's own machine only.
            let active = live.data().and_then(|data| data.active_id());
            machines.retain(|it| Some(&it.id) == active.as_ref());
        } else {
            // A saved host is not among the environments before its tunnel is there.
            let waiting = live.saved().iter().filter(|saved| {
                saved.enabled && saved.ssh.is_some() && machines.iter().all(|it| it.id != saved.id)
            });
            let waiting: Vec<Known> = waiting
                .map(|saved| Known {
                    id: saved.id.clone(),
                    label: saved.label.clone(),
                    primary: false,
                    connected: false,
                    config: None,
                    projects: Vec::new(),
                })
                .collect();
            machines.extend(waiting);
        }
        machines.sort_by(|a, b| {
            let own = b.primary.cmp(&a.primary);
            own.then_with(|| locale_compare(&a.label, &b.label))
        });
        machines
    }

    /// Goes on to the folders of a machine.
    fn pick_machine(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let machines = self.machines(cx);
        let Some(machine) = machines.get(at) else {
            let host = self.new_hosts(cx).into_iter().nth(at - machines.len());
            if let Some(host) = host {
                self.connect_host(SshTarget::from(&host), window, cx);
            }
            return;
        };
        if machine.connected {
            self.go_to(machine.id.clone(), window, cx);
        }
    }

    fn go_to(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if !self.recorded && self.environment.as_ref() != Some(&id) {
            self.environment = Some(id);
            self.discovery = None;
            // What is held came from another machine.
            self.connected = false;
            self.read_server(cx);
            self.discover(cx);
        }
        self.show(Step::Folder, window, cx);
    }

    /// The hosts of `~/.ssh` that no saved environment reaches.
    fn new_hosts(&self, cx: &App) -> Vec<SshHost> {
        match Live::get(cx) {
            Some(live) => ssh::unsaved_hosts(self.hosts.clone(), live.saved()),
            None => Vec::new(),
        }
    }

    /// Whether this copy of the app can connect to hosts over SSH here.
    fn offers_ssh(&self, cx: &App) -> bool {
        let can = Live::get(cx).is_some_and(|live| live.ssh().is_some());
        can && !self.recorded && self.added.is_none()
    }

    /// Reads the hosts each time the machines are shown, as the user may have changed the files.
    fn read_hosts(&mut self, cx: &mut Context<Self>) {
        if !self.offers_ssh(cx) {
            return;
        }
        let Some(home) = Live::get(cx).and_then(|live| live.ssh().map(|ssh| ssh.home.clone()))
        else {
            return;
        };
        let found = cx.background_spawn(async move { discover_ssh_hosts(&home) });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                this.hosts = found;
                cx.notify();
            });
        })
        .detach();
    }

    fn connect_host(&mut self, target: SshTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Step::Connecting(target.clone()), window, cx);
        self.connecting = Some(ssh::connect(cx, target, |this, result, cx| {
            let (window, dialog) = (this.window, cx.entity());
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    dialog.update(cx, |this, cx| this.host_answered(result, window, cx));
                });
            });
        }));
    }

    fn host_answered(
        &mut self,
        result: Result<String, LiveError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The user went back in the meantime.
        if self.connecting.take().is_none() {
            return;
        }
        match result {
            Ok(id) => self.go_to(id, window, cx),
            Err(error) => {
                self.show(Step::Machine, window, cx);
                self.ssh_error = Some(error.to_string());
            }
        }
    }

    fn read_server(&mut self, cx: &mut Context<Self>) {
        let target = self.target(cx);
        let connected = target
            .as_ref()
            .is_some_and(|it| it.status() == ConnectionStatus::Connected);
        let config = target.and_then(|it| it.server_config());
        let reconnected = connected && !self.connected;
        if connected == self.connected && config == self.config {
            return;
        }
        self.connected = connected;
        self.config = config;
        if reconnected {
            self.browse(cx);
        }
        cx.notify();
    }

    fn settings(&self) -> Option<&Value> {
        self.config.as_deref()?.get("settings")
    }

    fn windows(&self) -> bool {
        text(self.config.as_deref(), "/environment/platform/os") == Some("windows")
    }

    fn label(&self) -> &str {
        text(self.config.as_deref(), "/environment/label").unwrap_or(strings::THIS_COMPUTER)
    }

    fn new_projects_root(&self) -> Option<&str> {
        text(self.config.as_deref(), "/newProjectsRoot")
    }

    fn start_path(&self) -> String {
        model::initial_path(
            self.settings()
                .and_then(|it| it.get("addProjectBaseDirectory")?.as_str()),
        )
    }

    fn value(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn set_value(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = value.to_owned();
        self.input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        self.typed(cx);
    }

    fn show(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let (placeholder, value) = match &step {
            Step::Folder => (String::new(), self.start_path()),
            Step::Destination(picked) => {
                let ghq = self
                    .settings()
                    .and_then(|it| it.get("ghqCloneLayout")?.as_bool())
                    .unwrap_or(false);
                let repository = picked.host.map(|_| picked.title.as_str());
                let destination =
                    model::clone_destination(&self.start_path(), &picked.url, repository, ghq);
                (String::new(), destination)
            }
            Step::Browse => (strings::ENTER_PATH.to_owned(), self.start_path()),
            Step::Repository(kind) => (placeholder_for(*kind), String::new()),
            Step::New => (strings::PROJECT_NAME.to_owned(), String::new()),
            Step::Sources => (strings::SEARCH.to_owned(), String::new()),
            Step::Machine | Step::Connecting(_) => (String::new(), String::new()),
        };
        self.step = step;
        self.highlight = None;
        self.listing = None;
        self.listing_error = None;
        self.asked = None;
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value(value, window, cx);
        });
        self.ssh_error = None;
        if self.step == Step::Machine {
            self.read_hosts(cx);
        }
        if matches!(self.step, Step::Machine | Step::Connecting(_)) {
            self.focus.focus(window, cx);
        } else {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.browse(cx);
        cx.notify();
    }

    fn typed(&mut self, cx: &mut Context<Self>) {
        self.highlight = None;
        self.browse(cx);
        cx.notify();
    }

    /// The folder the field shows now, on the steps that list folders.
    fn directory(&self, cx: &App) -> Option<String> {
        let value = self.value(cx);
        let directory = match self.step {
            Step::Folder => model::directory_path(&value),
            Step::Browse | Step::Destination(_) => model::browse_directory(&value),
            _ => return None,
        };
        (!directory.is_empty()).then_some(directory)
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let Some(directory) = self.directory(cx) else {
            return;
        };
        let shown = self.listing.as_ref().map(|it| &it.directory);
        if self.recorded || !self.connected || self.asked.as_ref() == Some(&directory) {
            return;
        }
        if self.asked.is_none() && shown == Some(&directory) {
            return;
        }
        self.asked = Some(directory.clone());
        let request = json!({ "partialPath": directory });
        let asked_of = self.environment.clone();
        live::call_in(
            cx,
            asked_of.clone(),
            "filesystem.browse",
            request,
            move |this, answer, cx| {
                // A later folder was asked for in the meantime.
                if this.asked.as_ref() != Some(&directory) || this.environment != asked_of {
                    return;
                }
                this.asked = None;
                match answer {
                    Ok(found) => {
                        this.listing = Some(parse_listing(directory, &found));
                        this.listing_error = None;
                    }
                    Err(error) => {
                        this.listing = None;
                        this.listing_error = Some(reason(&error));
                    }
                }
                cx.notify();
            },
        );
    }

    /// The rows of the folder list: `..` first, then the folders inside.
    fn rows(&self, cx: &App) -> Vec<(SharedString, String)> {
        let value = self.value(cx);
        let listed = self
            .listing
            .as_ref()
            .map(|listing| listing.parent.as_str())
            .filter(|parent| !parent.is_empty());
        let parent = model::parent_path(listed.unwrap_or(&value));
        let mut rows: Vec<(SharedString, String)> = parent
            .map(|parent| ("..".into(), parent))
            .into_iter()
            .collect();
        if let Some(listing) = &self.listing {
            let typed = match self.step {
                Step::Browse => value
                    .strip_prefix(&listing.directory)
                    .unwrap_or_default()
                    .to_lowercase(),
                _ => String::new(),
            };
            let matching = listing
                .entries
                .iter()
                .filter(|(name, _)| name.to_lowercase().starts_with(&typed));
            rows.extend(matching.cloned());
        }
        rows
    }

    fn open_folder(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, path)) = self.rows(cx).into_iter().nth(index) else {
            return;
        };
        let next = match &self.step {
            Step::Destination(picked) => model::destination_below(&path, &picked.leaf),
            _ if name == ".." => path,
            _ => model::directory_path(&path),
        };
        self.set_value(&next, window, cx);
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// The typed path, or the server's name for it once that folder is listed.
    fn chosen_path(&self, cx: &App) -> String {
        let value = self.value(cx).trim().to_owned();
        match &self.listing {
            Some(listing) if listing.directory == model::directory_path(&value) => {
                listing.parent.clone()
            }
            _ => value,
        }
    }

    fn step_highlight(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let count = match self.step {
            Step::Folder | Step::Browse | Step::Destination(_) => self.rows(cx).len(),
            Step::Sources => self.shown_sources(cx).len(),
            Step::Machine => self.machines(cx).len() + self.new_hosts(cx).len(),
            Step::Repository(_) | Step::New | Step::Connecting(_) => return false,
        };
        self.highlight = match (self.highlight, down) {
            (None, true) if count > 0 => Some(0),
            (Some(at), true) => Some((at + 1).min(count.saturating_sub(1))),
            (Some(at), false) => at.checked_sub(1),
            (None, _) => None,
        };
        if let Some(at) = self.highlight {
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
        cx.notify();
        true
    }

    /// Tab in a list of folders opens the highlighted one, or completes what is typed.
    fn tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !matches!(
            self.step,
            Step::Folder | Step::Browse | Step::Destination(_)
        ) {
            return false;
        }
        if let Some(at) = self.highlight {
            self.open_folder(at, window, cx);
            return true;
        }
        // The destination ends with the clone's own folder, which stays.
        if matches!(self.step, Step::Destination(_)) {
            return true;
        }
        let value = self.value(cx);
        let Some(directory) = self.listing.as_ref().map(|it| it.directory.clone()) else {
            return true;
        };
        let rows = self.rows(cx);
        let names: Vec<&str> = rows
            .iter()
            .map(|(name, _)| name.as_ref())
            .filter(|name| *name != "..")
            .collect();
        let typed = model::browse_filter(&value, &directory);
        match model::tab_completion(&names, typed) {
            Some((name, true)) => {
                if let Some(at) = rows.iter().position(|(row, _)| row.as_ref() == name) {
                    self.open_folder(at, window, cx);
                }
            }
            Some((name, false)) => self.set_value(&format!("{directory}{name}"), window, cx),
            None => {}
        }
        true
    }

    fn enter(&mut self, submit: bool, window: &mut Window, cx: &mut Context<Self>) {
        match (&self.step, self.highlight.filter(|_| !submit)) {
            (Step::Folder | Step::Browse | Step::Destination(_), Some(at)) => {
                self.open_folder(at, window, cx)
            }
            (Step::Sources, _) => self.pick_source(self.highlight.unwrap_or_default(), window, cx),
            (Step::Machine, Some(at)) => self.pick_machine(at, window, cx),
            (Step::Machine, None) | (Step::Connecting(_), _) => {}
            (Step::Folder | Step::Browse, None) => self.add_folder(cx),
            (Step::Repository(_), _) => self.lookup(window, cx),
            (Step::Destination(_), None) => self.clone_repository(cx),
            (Step::New, _) => self.create(cx),
        }
    }

    /// `Back` on the steps the web app's palette and dialog have it.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let step = match &self.step {
            Step::Folder => Step::Machine,
            Step::Connecting(_) => {
                self.connecting = None;
                Step::Machine
            }
            Step::Browse | Step::Repository(_) | Step::New => Step::Sources,
            Step::Destination(picked) => Step::Repository(picked.host),
            Step::Machine | Step::Sources => return,
        };
        self.show(step, window, cx);
    }

    fn close(&self, cx: &mut Context<Self>) {
        let window = self.window;
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| window.close_dialog(cx));
        });
    }

    fn warn(&self, title: &str, description: &str, cx: &mut Context<Self>) {
        let note = Notification::error(description.to_owned()).title(title.to_owned());
        let window = self.window;
        cx.defer(move |cx| notify(window, note, cx));
    }

    fn hand_over(&self, project: &str, cx: &mut App) {
        match &self.added {
            Some(added) => added(project, cx),
            None => open_draft(project, self.environment.as_deref(), cx),
        }
    }

    fn can_add(&self, cx: &App) -> bool {
        self.connected && !self.busy && !self.value(cx).trim().is_empty()
    }

    /// Adds the folder as a project, or goes to the project that is already there.
    fn add_folder(&mut self, cx: &mut Context<Self>) {
        if !self.can_add(cx) {
            return;
        }
        let path = match model::resolve_path(&self.chosen_path(cx), self.windows()) {
            Ok(path) if !path.is_empty() => path,
            Ok(_) => return,
            Err(message) => return self.warn(strings::FAILED_ADD, message, cx),
        };
        let shell = self.target(cx).and_then(|it| it.shell());
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let existing = snapshot.and_then(|snapshot| {
            let project = snapshot.projects.iter().find(|project| {
                project
                    .str("workspaceRoot")
                    .is_some_and(|root| model::same_folder(root, &path))
            })?;
            let latest = snapshot
                .threads
                .iter()
                .filter(|thread| thread.str("projectId") == Some(project.id()))
                .filter(|thread| thread.str("archivedAt").is_none())
                .max_by_key(|thread| {
                    thread
                        .str("latestUserMessageAt")
                        .or_else(|| thread.str("updatedAt"))
                        .map(str::to_owned)
                })
                .filter(|thread| thread.str("settledOverride") != Some("settled"))
                .map(|thread| thread.id().to_owned());
            let archived = project.str("archivedAt").is_some();
            Some((project.id().to_owned(), archived, latest))
        });
        if let Some((project, archived, latest)) = existing {
            if archived {
                let command = json!({
                    "type": "project.update",
                    "commandId": new_id(),
                    "projectId": project,
                    "archived": false,
                });
                let window = self.window;
                live::call_in(
                    cx,
                    self.environment.clone(),
                    "projects.mutate",
                    command,
                    move |_, answer, cx| {
                        if let Err(error) = answer {
                            notify_failure(window, strings::FAILED_UNARCHIVE, &error, cx);
                        }
                    },
                );
            }
            match latest.filter(|_| self.added.is_none()) {
                Some(thread) => {
                    let environment = text(self.config.as_deref(), "/environment/environmentId")
                        .unwrap_or(crate::data::LOCAL_ENVIRONMENT);
                    navigate(format!("/{environment}/{thread}"), cx);
                }
                None => self.hand_over(&project, cx),
            }
            return self.close(cx);
        }
        if !self.holds(ORCHESTRATION_OPERATE, cx) {
            return self.warn(strings::CANNOT_ADD_TITLE, strings::CANNOT_ADD, cx);
        }
        let project = new_id();
        let command = json!({
            "type": "project.create",
            "commandId": new_id(),
            "projectId": project,
            "title": model::project_title(&path),
            "workspaceRoot": path,
            "createWorkspaceRootIfMissing": true,
            "defaultModelSelection": null,
        });
        self.busy = true;
        cx.notify();
        live::call_in(
            cx,
            self.environment.clone(),
            "projects.mutate",
            command,
            move |this, answer, cx| {
                this.busy = false;
                match answer {
                    Ok(_) => {
                        this.hand_over(&project, cx);
                        this.close(cx);
                    }
                    Err(error) => this.warn(strings::FAILED_ADD, &reason(&error), cx),
                }
                cx.notify();
            },
        );
    }

    fn can_clone(&self, cx: &App) -> bool {
        self.holds(SOURCE_CONTROL_WRITE, cx) && self.holds(ORCHESTRATION_OPERATE, cx)
    }

    /// The first step of a clone: finds the repository a name or URL means.
    fn lookup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Step::Repository(kind) = self.step else {
            return;
        };
        let typed = self.value(cx).trim().to_owned();
        if typed.is_empty() || self.busy || !self.connected {
            return;
        }
        let ghq = self
            .settings()
            .and_then(|it| it.get("ghqCloneLayout")?.as_bool())
            .unwrap_or(false);
        let base = self.start_path();
        let Some(kind) = kind else {
            let url = model::pasted_clone_url(&typed);
            let picked = picked(None, typed, url.clone(), url, &base, ghq);
            return self.show(Step::Destination(Box::new(picked)), window, cx);
        };
        if model::is_incomplete_owner(kind, &typed) {
            return self.warn(strings::INCOMPLETE_TITLE, strings::INCOMPLETE, cx);
        }
        self.busy = true;
        cx.notify();
        let request = json!({ "provider": kind, "repository": typed });
        let handle = self.window;
        live::call_in(
            cx,
            self.environment.clone(),
            "sourceControl.lookupRepository",
            request,
            move |this, answer, cx| {
                this.busy = false;
                cx.notify();
                // The user went back while the server looked.
                if this.step != Step::Repository(Some(kind)) {
                    return;
                }
                let found = match answer {
                    Ok(found) => found,
                    Err(error) => {
                        return this.warn(strings::LOOKUP_FAILED, &reason(&error), cx);
                    }
                };
                let field = |key: &str| text(Some(&found), key).unwrap_or_default().to_owned();
                let https = model::host_by_kind(kind).is_some_and(|host| host.https_by_default);
                let url = field(if https { "/url" } else { "/sshUrl" });
                let title = field("/nameWithOwner");
                let picked = picked(Some(kind), title, url, field("/url"), &base, ghq);
                let view = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.show(Step::Destination(Box::new(picked)), window, cx);
                        });
                    });
                });
            },
        );
    }

    fn clone_repository(&mut self, cx: &mut Context<Self>) {
        let Step::Destination(picked) = self.step.clone() else {
            return;
        };
        if !self.connected || self.busy {
            return;
        }
        if !self.can_clone(cx) {
            return self.warn(strings::CLONE_UNAVAILABLE, strings::CLONE_PERMISSION, cx);
        }
        let destination = match model::resolve_path(&self.value(cx), self.windows()) {
            Ok(path) if !path.is_empty() => path,
            Ok(_) => return,
            Err(message) => return self.warn(strings::CLONE_FAILED, message, cx),
        };
        let project = new_id();
        let request = json!({
            "projectId": project,
            "title": model::project_title(&destination),
            "createdAt": iso_from_ms(now_ms()),
            "remoteUrl": picked.url,
            "destinationPath": destination,
        });
        self.busy = true;
        cx.notify();
        live::call_in(
            cx,
            self.environment.clone(),
            "projectClone.start",
            request,
            move |this, answer, cx| {
                this.busy = false;
                match answer {
                    Ok(_) => {
                        this.hand_over(&project, cx);
                        this.close(cx);
                    }
                    Err(error) => this.warn(strings::CLONE_FAILED, &reason(&error), cx),
                }
                cx.notify();
            },
        );
    }

    fn can_create(&self, cx: &App) -> bool {
        self.connected && !self.busy && !self.value(cx).trim().is_empty()
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if !self.can_create(cx) {
            return;
        }
        let name = self.value(cx).trim().to_owned();
        let target = self
            .publish
            .then(|| self.publish_target().map(|it| (it.host, it.owner)))
            .flatten();
        self.busy = true;
        cx.notify();
        let request = json!({ "name": name });
        live::call_in(
            cx,
            self.environment.clone(),
            "projects.createNew",
            request,
            move |this, answer, cx| {
                this.busy = false;
                cx.notify();
                let created = match answer {
                    Ok(created) => created,
                    Err(error) => {
                        return this.warn(strings::CREATE_FAILED, &reason(&error), cx);
                    }
                };
                let value = Some(&created);
                let root = text(value, "/workspaceRoot").unwrap_or_default().to_owned();
                let note = match text(value, "/commitError") {
                    None => Notification::success(root.clone())
                        .title(strings::CREATED.replace("{name}", &name)),
                    Some(error) => Notification::warning(
                        strings::PROJECT_IS_IN
                            .replace("{error}", error)
                            .replace("{path}", &root),
                    )
                    .title(strings::CREATED_WITHOUT_COMMIT.replace("{name}", &name)),
                };
                let window = this.window;
                cx.defer(move |cx| notify(window, note, cx));
                if let Some((host, owner)) = target {
                    publish(window, this.environment.clone(), host, owner, &root, cx);
                }
                if let Some(project) = text(value, "/projectId") {
                    this.hand_over(project, cx);
                }
                this.close(cx);
            },
        );
    }

    fn publish_targets(&self) -> Vec<model::PublishTarget> {
        model::publish_targets(self.settings(), self.discovery.as_ref())
    }

    /// The host picked for a new repository, or the first that can take one.
    fn publish_target(&self) -> Option<model::PublishTarget> {
        let mut targets = self.publish_targets();
        if targets.is_empty() {
            return None;
        }
        let at = targets
            .iter()
            .position(|target| Some(target.host.kind) == self.publish_kind)
            .unwrap_or_default();
        Some(targets.swap_remove(at))
    }

    fn sources(&self) -> Vec<Source> {
        let mut sources = Vec::new();
        if self.new_projects_root().is_some() {
            sources.push(Source::New);
        }
        sources.push(Source::Folder);
        sources.push(Source::Url);
        let hosts = model::offered_hosts(self.settings(), self.discovery.as_ref());
        sources.extend(hosts.into_iter().map(|host| {
            let hint = model::source_hint(self.discovery.as_ref(), host.kind);
            Source::Host(host, hint)
        }));
        sources
    }

    /// The sources whose title has what is typed.
    fn shown_sources(&self, cx: &App) -> Vec<Source> {
        let query = self.value(cx).trim().to_lowercase();
        self.sources()
            .into_iter()
            .filter(|source| source.title().to_lowercase().contains(&query))
            .collect()
    }

    /// Whether submitting would make the typed folder.
    fn will_create(&self, cx: &App) -> bool {
        let value = self.value(cx);
        let Some(listing) = &self.listing else {
            return false;
        };
        let leaf = value.trim().strip_prefix(&listing.directory);
        leaf.is_some_and(|leaf| {
            !leaf.is_empty() && !listing.entries.iter().any(|(name, _)| name == leaf)
        })
    }

    fn pick_source(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let step = match self.shown_sources(cx).into_iter().nth(at) {
            Some(Source::New) => Step::New,
            Some(Source::Folder) => Step::Browse,
            Some(Source::Url) => Step::Repository(None),
            Some(Source::Host(host, None)) => Step::Repository(Some(host.kind)),
            Some(Source::Host(_, Some(_))) | None => return,
        };
        self.show(step, window, cx);
    }
}

enum Source {
    New,
    Folder,
    Url,
    /// With what is missing before it can be used.
    Host(&'static Host, Option<String>),
}

impl Source {
    fn title(&self) -> String {
        match self {
            Self::New => strings::NEW_PROJECT.to_owned(),
            Self::Folder => strings::LOCAL_FOLDER.to_owned(),
            Self::Url => strings::GIT_URL.to_owned(),
            Self::Host(host, _) => {
                strings::SOURCE_REPOSITORY.replace("{source}", host.picker_label)
            }
        }
    }
}

fn placeholder_for(kind: Option<&str>) -> String {
    match kind.and_then(model::host_by_kind) {
        None => strings::ENTER_CLONE_URL.to_owned(),
        Some(host) => strings::ENTER_REPOSITORY
            .replace("{source}", host.picker_label)
            .replace("{hint}", host.path_hint),
    }
}

fn picked(
    host: Option<&'static str>,
    title: String,
    url: String,
    web_url: String,
    base: &str,
    ghq: bool,
) -> Picked {
    let repository = host.map(|_| title.as_str());
    let destination = model::clone_destination(base, &url, repository, ghq);
    Picked {
        leaf: model::project_title(&destination),
        host,
        title,
        url,
        web_url,
    }
}

/// A new thread in the project.
fn open_draft(project: &str, environment: Option<&str>, cx: &mut App) {
    // Project ids are UUIDs, which need no escaping.
    let machine = environment.map(|id| format!("&environment={}", encode(id)));
    let path = format!("/new?project={project}{}", machine.unwrap_or_default());
    navigate(path, cx);
}

fn publish(
    window: AnyWindowHandle,
    environment: Option<String>,
    host: &'static Host,
    owner: Option<String>,
    root: &str,
    cx: &mut Context<AddProjectDialog>,
) {
    let folder = model::project_title(root);
    let repository = match &owner {
        Some(owner) => format!("{owner}/{folder}"),
        None => folder,
    };
    let request = json!({
        "cwd": root,
        "provider": host.kind,
        "repository": repository,
        "visibility": "private",
    });
    let data = Live::get(cx).and_then(Live::data).cloned();
    let Some(data) = data else {
        return;
    };
    // The dialog closes at once, so the answer must not depend on it.
    let runtime = data.runtime().clone();
    let task = runtime.spawn(async move {
        let to = environment.as_deref();
        data.call(to, "sourceControl.publishRepository", request)
            .await
    });
    cx.spawn(async move |_, cx| {
        let Ok(answer) = task.await else {
            return;
        };
        let note = match answer {
            Ok(result) => {
                let name = text(Some(&result), "/repository/nameWithOwner")
                    .unwrap_or_default()
                    .to_owned();
                Notification::success(name).title(strings::PUBLISHED.replace("{label}", host.label))
            }
            Err(error) => {
                Notification::error(strings::PUBLISH_AGAIN.replace("{error}", &reason(&error)))
                    .title(strings::PUBLISH_FAILED.replace("{label}", host.label))
            }
        };
        cx.update(|cx| notify(window, note, cx));
    })
    .detach();
}

#[cfg(test)]
mod tests;
