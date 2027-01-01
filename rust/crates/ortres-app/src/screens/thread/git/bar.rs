//! Where a thread works: its workspace and its branch (`BranchToolbar.tsx`,
//! `BranchToolbarBranchSelector.tsx`, `BranchToolbarEnvModeSelector.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;
use serde_json::{Value, json};

use super::checkout::Checkout;
use super::machine::{self, Machine, Machines};
use super::place::{Place, new_thread_defaults, previous_worktree, target};
use super::strings;
use crate::data::{DataError, ORCHESTRATION_OPERATE, SOURCE_CONTROL_WRITE};
use crate::live::commands::{detach_sessions, dispatch, holds, notify_failure};
use crate::live::{self, Live};
use crate::screens::thread::page::{NewThread, PanelTab, ThreadContext, ThreadEvent};
use crate::screens::thread::panel::details::row;
use crate::screens::worktrees::repositories::{self, Repositories};
use crate::screens::worktrees::strings as words;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::shell::sidebar::encode;
use crate::shell::sidebar::picker::{Item, Picker, PickerEvent};
use crate::theme::Theme;
use crate::ui::{Switch, SwitchSize, Tooltip};

/// The value of the row that makes a new ref; no ref can start with a dash.
const CREATE: &str = "--create";

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ref {
    pub name: String,
    pub is_remote: bool,
    pub remote_name: Option<String>,
    pub current: bool,
    pub is_default: bool,
    pub worktree_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RefPage {
    pub refs: Vec<Ref>,
    pub next_cursor: Option<Value>,
    pub total_count: u64,
}

/// `sanitizeNewRefName`
pub fn new_ref_name(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join("-")
}

/// `BranchPickerRefItem`'s badge.
pub fn badge(item: &Ref, project_root: Option<&str>) -> Option<&'static str> {
    let elsewhere = item.worktree_path.is_some() && item.worktree_path.as_deref() != project_root;
    if item.current {
        Some(strings::BADGE_CURRENT)
    } else if elsewhere {
        Some(strings::BADGE_WORKTREE)
    } else if item.is_remote {
        Some(strings::BADGE_REMOTE)
    } else if item.is_default {
        Some(strings::BADGE_DEFAULT)
    } else {
        None
    }
}

/// `deriveLocalBranchNameFromRemoteRef`
pub(super) fn local_name(item: &Ref) -> &str {
    let remote = item.remote_name.as_deref().filter(|_| item.is_remote);
    remote
        .and_then(|remote| item.name.strip_prefix(remote)?.strip_prefix('/'))
        .filter(|name| !name.is_empty())
        .unwrap_or(&item.name)
}

struct OpenPicker {
    view: Entity<Picker>,
    query: String,
    page: Option<RefPage>,
    /// Only the answer to the latest question counts.
    asked: u64,
    loading_more: bool,
    _picked: Subscription,
}

/// How much of the bar is drawn: all of it under the message box, one row each in the details.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shows {
    Strip,
    WorkspaceRow,
    BranchRow,
}

pub struct BranchBar {
    pub(super) context: Entity<ThreadContext>,
    pub(super) shows: Shows,
    pub(super) place: Place,
    checkout: Option<Entity<Checkout>>,
    picker: Option<OpenPicker>,
    asked: u64,
    /// The branch just picked, shown until the status says the same.
    picked: Option<String>,
    busy: bool,
    looking_for_base: bool,
    recorded: bool,
    pub(super) machines: Machines,
    /// The project the choices of a new thread were filled in for.
    settled: Option<String>,
    /// The project whose machines were asked for their room.
    pub(super) balanced: Option<String>,
    /// For a project that tracks repositories, before its thread is sent.
    repositories: Option<Entity<Repositories>>,
    /// The workspace menu while it is open.
    workspaces: Option<(Entity<PopupMenu>, Subscription)>,
    hosts: Option<(Entity<PopupMenu>, Subscription)>,
    _checkout: Option<Subscription>,
    _context: Subscription,
    _keys: Subscription,
}

impl BranchBar {
    pub fn new(context: Entity<ThreadContext>, shows: Shows, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let keys = cx.observe_keystrokes(|this, event, window, cx| {
            if event.action.is_none() && this.shows == Shows::Strip {
                this.shortcut(&event.keystroke, window, cx);
            }
        });
        let mut this = Self {
            context,
            shows,
            place: Place::default(),
            checkout: None,
            picker: None,
            asked: 0,
            picked: None,
            busy: false,
            looking_for_base: false,
            recorded: false,
            machines: Machines::default(),
            balanced: None,
            settled: None,
            repositories: None,
            _checkout: None,
            workspaces: None,
            hosts: None,
            _context: changed,
            _keys: keys,
        };
        this.follow(cx);
        this
    }

    pub fn recorded(
        context: Entity<ThreadContext>,
        place: Place,
        checkout: Entity<Checkout>,
        shows: Shows,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(context, shows, cx);
        this.place = place;
        this.checkout = Some(checkout);
        this.recorded = true;
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.recorded {
            return;
        }
        let place = Place::read(self.context.read(cx), cx);
        let machines = Machines::read(place.project.as_ref(), place.thread.is_none(), cx);
        let switched = machines.active != self.machines.active;
        if machines != self.machines {
            self.machines = machines;
            cx.notify();
        }
        if place != self.place || switched {
            let moved = switched || place.cwd() != self.place.cwd();
            let other_project = self.repositories_of(&place) != self.repositories_of(&self.place);
            self.place = place;
            if other_project {
                self.follow_repositories(cx);
            }
            if moved {
                self.picked = None;
                self.checkout = self.place.cwd().map(|cwd| Checkout::of(cwd, cx));
                self._checkout = self
                    .checkout
                    .as_ref()
                    .map(|checkout| cx.observe(checkout, |this, _, cx| this.on_status(cx)));
            }
            cx.notify();
        }
        self.settle_new_thread(cx);
        self.balance(cx);
    }

    /// The project whose repositories the user can choose from (`offersRepositoryChoice`).
    fn repositories_of<'a>(&self, place: &'a Place) -> Option<&'a str> {
        let project = place.project.as_ref()?;
        let offers = self.shows == Shows::Strip && place.thread.is_none();
        (offers && place.tracks_folders()).then(|| project.id())
    }

    fn follow_repositories(&mut self, cx: &mut Context<Self>) {
        let project = self.repositories_of(&self.place).map(str::to_owned);
        let root = self.place.project_root().unwrap_or_default().to_owned();
        let had_one = self.repositories.is_some();
        self.repositories = project.map(|id| {
            let context = self.context.clone();
            let view = cx.new(|cx| Repositories::new(context, id, root, cx));
            // Whether there is a worktree to choose depends on what it finds.
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            view
        });
        if had_one {
            self.change_new_thread(cx, |next| next.repositories = None);
        }
    }

    fn has_repositories(&self, cx: &App) -> bool {
        let view = self.repositories.as_ref();
        view.is_some_and(|view| view.read(cx).has_choices())
    }

    /// A plain folder, which has no branch of its own; not one that is still being read.
    fn is_plain(&self, cx: &App) -> bool {
        let local = self.checkout.as_ref();
        let local = local.and_then(|checkout| checkout.read(cx).local());
        local.is_some_and(|local| !local.is_repo)
    }

    fn on_status(&mut self, cx: &mut Context<Self>) {
        if self.picked.is_some() && self.picked.as_deref() == self.status_branch(cx).as_deref() {
            self.picked = None;
        }
        self.settle_new_thread(cx);
        cx.notify();
    }

    fn status_branch(&self, cx: &App) -> Option<String> {
        self.checkout.as_ref()?.read(cx).local()?.ref_name.clone()
    }

    /// Fills in what the user did not choose for a new thread: the server's defaults, the branch
    /// of its checkout, or the default branch for a worktree of its own.
    fn settle_new_thread(&mut self, cx: &mut Context<Self>) {
        let (None, Some(project)) = (&self.place.thread, &self.place.project) else {
            return;
        };
        let held = self.context.read(cx).new_thread().clone();
        let shown = Some(project.id().to_owned());
        // A project that was just added is asked for before the list has it, and another one
        // stands in for it. One that was here before and is not any more was removed.
        if held.project_id.is_some() && held.project_id != shown && held.project_id != self.settled
        {
            return;
        }
        let mut next = held.clone();
        next.project_id.clone_from(&shown);
        if next.new_worktree.is_none()
            && let Some(live) = Live::get(cx)
            && let (Some(config), Some(shell)) = (live.server_config(), live.shell())
        {
            let has_threads = shell.snapshot.as_ref().is_some_and(|snapshot| {
                let mut threads = snapshot.threads.iter();
                threads.any(|thread| thread.str("projectId") == Some(project.id()))
            });
            let (worktree, origin) = new_thread_defaults(&config, project, has_threads);
            next.new_worktree = Some(worktree && next.worktree_path.is_none());
            next.start_from_origin = origin;
        }
        if next.new_worktree == Some(true) && self.is_plain(cx) {
            // Each repository without this branch, or with `HEAD`, starts from its default one.
            let base = repositories::base_branch(project.id(), cx);
            next.branch = Some(if base.is_empty() { "HEAD".into() } else { base });
        } else if next.new_worktree != Some(true) {
            next.branch = self.status_branch(cx).or(next.branch);
        } else if next.branch.is_none() {
            self.look_for_base(cx);
        }
        self.settled = shown;
        if next != held {
            self.context
                .update(cx, |context, cx| context.set_new_thread(next, cx));
        }
    }

    /// `resolveDefaultWorktreeBaseBranch`
    fn look_for_base(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self
            .place
            .project_root()
            .filter(|_| !self.looking_for_base && is_repo(self.checkout.as_ref(), cx))
        else {
            return;
        };
        self.looking_for_base = true;
        let request = json!({ "cwd": root });
        live::call(cx, "vcs.listRefs", request, |this, answer, cx| {
            // A failure is asked again when the picker opens, not in a loop here.
            let Some(page) = answer.ok().and_then(read_page) else {
                return;
            };
            this.looking_for_base = false;
            let refs = &page.refs;
            let base = refs.iter().find(|item| item.is_default);
            let Some(base) = base.or_else(|| refs.iter().find(|item| item.current)) else {
                this.looking_for_base = true;
                return;
            };
            let name = base.name.clone();
            this.change_new_thread(cx, |next| {
                if next.new_worktree == Some(true) && next.branch.is_none() {
                    next.branch = Some(name);
                }
            });
        });
    }

    fn change_new_thread(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut NewThread)) {
        self.context.update(cx, |context, cx| {
            let mut next = context.new_thread().clone();
            change(&mut next);
            context.set_new_thread(next, cx);
        });
    }

    /// Picking a ref only says what the new worktree starts from.
    fn picks_base(&self) -> bool {
        self.place.thread.is_none() && self.place.new_worktree
    }

    fn can_move_thread(&self, cx: &App) -> bool {
        self.recorded || self.place.thread.is_none() || holds(cx, ORCHESTRATION_OPERATE)
    }

    fn can_switch(&self, cx: &App) -> bool {
        self.recorded || holds(cx, SOURCE_CONTROL_WRITE)
    }

    /// `resolveBranchToolbarValue`
    fn branch(&self, cx: &App) -> Option<String> {
        if self.picks_base() {
            return self.place.branch.clone();
        }
        let shown = self.picked.clone().or_else(|| self.status_branch(cx));
        shown.or_else(|| self.place.branch.clone())
    }

    fn target_of(&self, item: &Ref) -> Option<super::place::Target> {
        Some(target(
            self.place.project_root()?,
            None,
            self.place.worktree_path.as_deref(),
            item.worktree_path.as_deref(),
            item.is_default,
        ))
    }

    /// Whether picking `item` would take a running agent out of its folder.
    fn is_blocked(&self, item: &Ref) -> bool {
        let moves = self
            .target_of(item)
            .is_some_and(|target| target.worktree_path != self.place.worktree_path);
        !self.picks_base() && moves && self.place.is_running()
    }

    fn open_picker(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !open {
            self.picker = None;
            return;
        }
        let view = cx.new(|cx| {
            Picker::new(
                strings::SEARCH_REFS,
                strings::NO_REFS,
                Vec::new(),
                window,
                cx,
            )
        });
        let picked = cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
            PickerEvent::Picked { value, .. } => this.pick(value.clone(), window, cx),
            PickerEvent::QueryChanged(query) => {
                if let Some(picker) = &mut this.picker {
                    query.as_str().clone_into(&mut picker.query);
                }
                this.load(false, cx);
                this.show_refs(cx);
            }
            PickerEvent::EndReached => this.load(true, cx),
        });
        self.picker = Some(OpenPicker {
            view,
            query: String::new(),
            page: None,
            asked: 0,
            loading_more: false,
            _picked: picked,
        });
        if let Some(checkout) = self.checkout.clone().filter(|_| !self.recorded) {
            checkout.update(cx, |checkout, cx| checkout.refresh(cx));
        }
        self.load(false, cx);
    }

    /// Asks for the refs that match the search, or for the next page of them.
    fn load(&mut self, more: bool, cx: &mut Context<Self>) {
        let Some(cwd) = self.place.cwd().map(str::to_owned) else {
            return;
        };
        let Some(picker) = &mut self.picker else {
            return;
        };
        let mut request = json!({ "cwd": cwd });
        let query = new_ref_name(&picker.query);
        if !query.is_empty() {
            request["query"] = json!(query.chars().take(256).collect::<String>());
        }
        if more {
            let cursor = picker.page.as_ref().and_then(|it| it.next_cursor.clone());
            let Some(cursor) = cursor.filter(|_| !picker.loading_more) else {
                return;
            };
            request["cursor"] = cursor;
        }
        self.asked += 1;
        let asked = self.asked;
        picker.asked = asked;
        picker.loading_more = more;
        cx.notify();
        live::call(cx, "vcs.listRefs", request, move |this, answer, cx| {
            this.take_refs(asked, more, answer, cx);
        });
    }

    fn take_refs(
        &mut self,
        asked: u64,
        more: bool,
        answer: Result<Value, DataError>,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.picker.as_mut().filter(|it| it.asked == asked) else {
            return;
        };
        picker.loading_more = false;
        let mut page = answer.ok().and_then(read_page).unwrap_or_default();
        if more && let Some(held) = picker.page.take() {
            let mut refs = held.refs;
            refs.append(&mut page.refs);
            page.refs = refs;
        }
        picker.page = Some(page);
        self.show_refs(cx);
        cx.notify();
    }

    fn show_refs(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = &self.picker else {
            return;
        };
        let refs = picker.page.as_ref().map_or(&[][..], |page| &page.refs);
        let current = self.branch(cx);
        let can_switch = self.can_switch(cx);
        let can_move = self.can_move_thread(cx);
        let mut items: Vec<Item> = refs
            .iter()
            .map(|item| {
                let reuses = self.target_of(item).is_some_and(|target| target.reuses);
                let usable = can_move
                    && (can_switch || self.picks_base() || reuses)
                    && !self.is_blocked(item);
                let row = Item::new(item.name.clone(), item.name.clone())
                    .selected(current.as_deref() == Some(item.name.as_str()))
                    .disabled(!usable);
                match badge(item, self.place.project_root()) {
                    Some(badge) => row.detail(badge),
                    None => row,
                }
            })
            .collect();
        let name = new_ref_name(&picker.query);
        let is_new = !name.is_empty() && !refs.iter().any(|item| item.name == name);
        if is_new && !self.picks_base() && can_switch && can_move {
            let label = strings::CREATE_REF.replace("{name}", &name);
            items.push(Item::new(CREATE, label).always());
        }
        picker
            .view
            .update(cx, |picker, cx| picker.set_items(items, cx));
    }

    fn pick(&mut self, value: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        cx.notify();
        let handle = window.window_handle();
        if value == CREATE {
            self.create(new_ref_name(&picker.query), handle, cx);
            return;
        }
        let refs = picker.page.map(|page| page.refs).unwrap_or_default();
        let Some(item) = refs.into_iter().find(|item| item.name == value.as_ref()) else {
            return;
        };
        if self.picks_base() {
            self.change_new_thread(cx, |next| next.branch = Some(item.name));
            return;
        }
        let Some(folder) = item.worktree_path.clone() else {
            self.switch_to(item, handle, cx);
            return;
        };
        // The list can be older than a checkout the agent made itself, so the worktree is asked.
        let request = json!({
            "cwd": folder,
            "query": item.name,
            "refKind": "local",
            "limit": 1,
        });
        live::call(cx, "vcs.listRefs", request, move |this, answer, cx| {
            let refs = answer.ok().and_then(read_page).unwrap_or_default().refs;
            let there = refs
                .iter()
                .any(|found| found.name == item.name && !found.is_remote && found.current);
            let worktree_path = item.worktree_path.clone().filter(|_| there);
            this.switch_to(
                Ref {
                    worktree_path,
                    ..item
                },
                handle,
                cx,
            );
        });
    }

    fn switch_to(&mut self, item: Ref, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(target) = self.target_of(&item).filter(|_| !self.busy) else {
            return;
        };
        if self.is_blocked(&item) {
            return;
        }
        let stays = target.worktree_path == self.place.worktree_path;
        if target.reuses && !(stays && self.can_switch(cx)) {
            self.move_thread(item.name, target.worktree_path, window, cx);
            return;
        }
        if !self.can_change_branch(window, cx) {
            return;
        }
        let name = local_name(&item).to_owned();
        self.picked = Some(name.clone());
        self.busy = true;
        let request = json!({ "cwd": target.checkout, "refName": item.name });
        live::call(cx, "vcs.switchRef", request, move |this, answer, cx| {
            this.busy = false;
            match answer {
                Ok(answer) => {
                    let said = answer.get("refName").and_then(Value::as_str);
                    let name = said.filter(|_| item.is_remote).unwrap_or(&name).to_owned();
                    this.move_thread(name, target.worktree_path, window, cx);
                }
                Err(error) => {
                    this.picked = None;
                    notify_failure(window, strings::SWITCH_FAILED, &error, cx);
                }
            }
            cx.notify();
        });
    }

    fn create(&mut self, name: String, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(cwd) = self.place.cwd().filter(|_| !self.busy) else {
            return;
        };
        if name.is_empty() || !self.can_change_branch(window, cx) {
            return;
        }
        let request = json!({ "cwd": cwd, "refName": name, "switchRef": true });
        self.picked = Some(name.clone());
        self.busy = true;
        live::call(cx, "vcs.createRef", request, move |this, answer, cx| {
            this.busy = false;
            match answer {
                Ok(answer) => {
                    let said = answer.get("refName").and_then(Value::as_str);
                    let name = said.unwrap_or(&name).to_owned();
                    let worktree = this.place.worktree_path.clone();
                    this.move_thread(name, worktree, window, cx);
                }
                Err(error) => {
                    this.picked = None;
                    notify_failure(window, strings::CREATE_FAILED, &error, cx);
                }
            }
            cx.notify();
        });
    }

    fn can_change_branch(&self, window: AnyWindowHandle, cx: &mut Context<Self>) -> bool {
        let can = self.can_switch(cx) && self.can_move_thread(cx);
        if !can {
            let note =
                Notification::error(strings::CANNOT_CHANGE_BRANCH).title(strings::UNAVAILABLE);
            crate::live::commands::notify(window, note, cx);
        }
        can
    }

    /// `setThreadBranch`: records the branch and folder with the thread.
    fn move_thread(
        &mut self,
        branch: String,
        worktree_path: Option<String>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.place.thread.clone() else {
            self.change_new_thread(cx, |next| {
                next.new_worktree = Some(false);
                next.branch = Some(branch);
                next.worktree_path = worktree_path;
            });
            return;
        };
        let moves = worktree_path != self.place.worktree_path;
        if moves && self.place.is_running() {
            let note = Notification::warning(strings::TURN_IS_RUNNING);
            crate::live::commands::notify(window, note, cx);
            return;
        }
        let id = thread.id().to_owned();
        let command = json!({
            "type": "thread.metadata.update",
            "threadId": id,
            "branch": branch,
            "worktreePath": worktree_path,
        });
        let send = move |_: &mut Self, cx: &mut Context<Self>| {
            dispatch(cx, command, move |this, answer, cx| {
                if let Err(error) = answer {
                    this.picked = None;
                    notify_failure(window, strings::SWITCH_FAILED, &error, cx);
                    cx.notify();
                }
            });
        };
        let runtime = thread
            .get("runtime")
            .is_some_and(|runtime| !runtime.is_null());
        if moves && runtime {
            // The agent holds the old folder; the next message starts it in the new one.
            detach_sessions(cx, id, send);
        } else {
            send(self, cx);
        }
    }

    fn previous(&self, cx: &App) -> Option<(String, Option<String>)> {
        let shell = Live::get(cx)?.shell()?;
        let snapshot = shell.snapshot.as_ref()?;
        previous_worktree(
            &snapshot.threads,
            self.place.project.as_ref()?.id(),
            self.place.worktree_path.as_deref(),
        )
    }

    /// The keys that open the menus of the bar (`BranchToolbar.tsx`).
    fn shortcut(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let held = &keystroke.modifiers;
        let pressed = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let keymap = shortcuts::keymap(cx);
        let command = keymap.command_for(
            &keystroke.key,
            pressed,
            ShortcutContext::default(),
            cfg!(target_os = "macos"),
        );
        let is_new = self.place.thread.is_none();
        match command {
            Some("composer.host") if self.picks_machine() && !self.busy => {
                let open = self.hosts.is_none();
                self.open_hosts(open, window, cx);
            }
            Some("composer.cycleHost") if self.picks_machine() => {
                if let Some(next) = self.machines.next().cloned() {
                    self.choose_machine(next, window, cx);
                }
            }
            Some("composer.branch") if !self.busy && self.checkout.is_some() => {
                let open = self.picker.is_none();
                self.open_picker(open, window, cx);
            }
            Some("composer.workspace") if is_new => {
                let open = self.workspaces.is_none();
                self.open_workspaces(open, window, cx);
            }
            Some("composer.previousWorktree") if is_new => {
                if let Some((path, branch)) = self.previous(cx) {
                    self.choose(Choice::Previous(path, branch), cx);
                }
            }
            _ => {}
        }
    }

    fn open_workspaces(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !open {
            self.workspaces = None;
            return;
        }
        let view = cx.entity();
        let menu = PopupMenu::build(window, cx, move |menu, _, cx| {
            Self::workspace_items(menu, &view, cx)
        });
        let dismissed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.workspaces = None;
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.workspaces = Some((menu, dismissed));
    }

    fn open_hosts(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if !open {
            self.hosts = None;
            return;
        }
        let (view, machines) = (cx.entity(), self.machines.clone());
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            Self::machine_items(menu, &machines, &view)
        });
        let dismissed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.hosts = None;
            cx.notify();
        });
        menu.focus_handle(cx).focus(window, cx);
        self.hosts = Some((menu, dismissed));
    }

    /// `resolveLockedWorkspaceLabel` for a thread, the choice itself for a new one.
    fn workspace_label(&self) -> String {
        match (&self.place.thread, &self.place.worktree_path) {
            (Some(_), Some(path)) => crate::shell::sidebar::worktree_name(path).to_owned(),
            (Some(_), None) => strings::LOCAL_CHECKOUT.to_owned(),
            (None, _) if self.place.new_worktree => strings::NEW_WORKTREE.to_owned(),
            (None, Some(_)) => strings::CURRENT_WORKTREE.to_owned(),
            (None, None) => strings::CURRENT_CHECKOUT.to_owned(),
        }
    }

    /// Moves the thread that is not sent yet to another machine, which the page then reads.
    fn choose_machine(&mut self, chosen: Machine, window: &mut Window, cx: &mut Context<Self>) {
        if self.place.thread.is_some() || chosen.id == self.machines.active || self.busy {
            return;
        }
        let handle = window.window_handle();
        if let Some(project_id) = chosen.project_id {
            self.move_to(&chosen.id, project_id, cx);
            return;
        }
        self.busy = true;
        cx.notify();
        let environment = chosen.id.clone();
        live::run(
            cx,
            move |data| async move {
                data.call(Some(&environment), "projects.ensureScratch", json!({}))
                    .await
            },
            move |this, answer, cx| {
                this.busy = false;
                cx.notify();
                match answer {
                    Ok(answer) => {
                        if let Some(id) = answer["projectId"].as_str() {
                            this.move_to(&chosen.id, id.to_owned(), cx);
                        }
                    }
                    Err(error) => notify_failure(handle, strings::MACHINE_FAILED, &error, cx),
                }
            },
        );
    }

    pub(super) fn move_to(
        &mut self,
        environment: &str,
        project_id: String,
        cx: &mut Context<Self>,
    ) {
        crate::shell::navigate(
            format!(
                "/new?project={}&environment={}&machine=chosen",
                encode(&project_id),
                encode(environment)
            ),
            cx,
        );
        self.looking_for_base = false;
        // The branch and folder belong to the machine that was left.
        self.change_new_thread(cx, |next| {
            *next = NewThread {
                project_id: Some(project_id),
                new_worktree: next.new_worktree,
                start_from_origin: next.start_from_origin,
                machine_chosen: true,
                ..NewThread::default()
            };
        });
    }

    /// The "Run on" rows of a menu.
    fn machine_items(mut menu: PopupMenu, machines: &Machines, view: &Entity<Self>) -> PopupMenu {
        menu = menu.label(strings::RUN_ON);
        for choice in &machines.list {
            let (view, chosen) = (view.clone(), choice.clone());
            menu = menu.item(
                PopupMenuItem::new(choice.label.clone())
                    .icon(machine::icon(&choice.kind))
                    .checked(choice.id == machines.active)
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            this.choose_machine(chosen.clone(), window, cx);
                        });
                    }),
            );
        }
        menu
    }

    /// Whether the machine of an unsent thread can be changed here.
    fn picks_machine(&self) -> bool {
        self.place.thread.is_none() && self.machines.list.len() > 1
    }

    /// The machine the thread runs on: a choice for a new thread, its name otherwise.
    fn render_machine(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.machines.is_shown() {
            return None;
        }
        let current = self.machines.current()?;
        let (label, icon) = (current.label.clone(), machine::icon(&current.kind));
        if !self.picks_machine() {
            let full = label.clone();
            let locked = h_flex()
                .id("thread-machine")
                .min_w_0()
                .max_w(px(180.))
                .gap_1()
                .px_1()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(Icon::new(icon).size(px(14.)))
                .child(div().min_w_0().truncate().child(label))
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx));
            return Some(locked.into_any_element());
        }
        let trigger = KitButton::new("thread-machine-button")
            .icon(icon)
            .label(label.clone())
            .tooltip(label)
            .ghost()
            .xsmall()
            .max_w(px(180.))
            .disabled(self.busy);
        let menu = self.hosts.as_ref().map(|(menu, _)| menu.clone());
        // As the menu button of the kit does it: the menu takes the keys and closes itself.
        let picker = Popover::new("thread-machine-menu")
            .appearance(false)
            .overlay_closable(false)
            .trigger(trigger)
            .open(menu.is_some())
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.open_hosts(*open, window, cx);
            }))
            .when_some(menu.as_ref(), |popover, menu| {
                popover.track_focus(&menu.focus_handle(cx))
            })
            .content(move |_, _, _| div().children(menu.clone()));
        Some(picker.into_any_element())
    }

    /// The details have one row for the machine and the workspace.
    fn render_run_row(
        &self,
        theme: &Theme,
        has_workspace: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(current) = self.machines.current().filter(|_| self.machines.is_shown()) else {
            return self.render_workspace(theme, cx);
        };
        let (label, icon) = (current.label.clone(), machine::icon(&current.kind));
        let content = row::content(row::icon(icon, theme), label.clone(), theme);
        let has_menu = self.place.thread.is_none() && (has_workspace || self.picks_machine());
        if !has_menu {
            return row::plain("thread-workspace-row", content)
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .into_any_element();
        }
        let content = content.child(row::icon(IconName::ChevronDown, theme));
        let (view, machines) = (cx.entity(), self.machines.clone());
        let picks = self.picks_machine();
        row::button("thread-workspace-row", label, content)
            .dropdown_menu(move |mut menu, _, cx| {
                if picks {
                    menu = Self::machine_items(menu, &machines, &view);
                    if has_workspace {
                        menu = menu.separator();
                    }
                }
                if has_workspace {
                    menu = Self::workspace_items(menu, &view, cx);
                }
                menu
            })
            .into_any_element()
    }

    /// `ComposerWorkspaceStatus`; a click opens the workspace in the thread's details.
    /// Whether it can say yet where the thread works.
    pub fn knows_place(&self, cx: &App) -> bool {
        let checkout = self.checkout.as_ref();
        self.place.is_scratch() || checkout.is_some_and(|it| it.read(cx).local().is_some())
    }

    fn render_status(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let local = self.checkout.as_ref().and_then(|it| it.read(cx).local());
        let is_repo = match local {
            _ if self.place.is_scratch() => false,
            Some(local) => local.is_repo,
            None => return None,
        };
        let color = theme.colors.muted_foreground.opacity(0.7);
        let mark = |icon: IconName| Icon::new(icon).size(px(12.)).flex_shrink_0();
        let content = h_flex().min_w_0().gap_1p5().text_xs().text_color(color);
        let (label, content) = if is_repo {
            let (icon, workspace) = if self.place.worktree_path.is_some() {
                (IconName::FolderGit2, strings::CURRENT_WORKTREE)
            } else {
                (IconName::FolderGit, strings::CURRENT_CHECKOUT)
            };
            let (head, branch) = match self.branch(cx) {
                Some(branch) => (IconName::GitBranch, branch),
                None => (
                    IconName::GitCommitHorizontal,
                    strings::DETACHED_LABEL.to_owned(),
                ),
            };
            let label = format!("{branch} · {workspace}");
            let content = content
                .child(mark(head))
                .child(div().min_w_0().truncate().child(branch))
                .child("·")
                .child(mark(icon))
                .child(div().flex_shrink_0().child(workspace));
            (label, content)
        } else {
            let content = content
                .child(mark(IconName::Folder))
                .child(strings::NOT_A_REPOSITORY);
            (strings::NOT_A_REPOSITORY.to_owned(), content)
        };
        let context = self.context.clone();
        let button = KitButton::new("thread-workspace-status")
            .ghost()
            .xsmall()
            .max_w_full()
            .accessibility_label(label)
            .child(content)
            .on_click(move |_, _, cx| {
                context.update(cx, |_, cx| {
                    cx.emit(ThreadEvent::OpenPanel(PanelTab::Details));
                });
            });
        Some(
            div()
                .flex()
                .justify_center()
                .child(button)
                .into_any_element(),
        )
    }

    fn render_workspace(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let label = self.workspace_label();
        let icon = if self.place.new_worktree {
            IconName::FolderGit2
        } else if self.place.worktree_path.is_some() {
            IconName::FolderGit
        } else {
            IconName::Folder
        };
        // In the details the row names the machine, with the folder's mark at its end.
        let machine = (self.shows == Shows::WorkspaceRow)
            .then(|| machine_name(cx))
            .flatten();
        let folder = icon;
        let has_machine = machine.is_some();
        let (icon, label) = machine.map_or((icon, label), |name| (IconName::Server, name));
        // Without a repository there is nothing to choose, only what to say.
        let says_only =
            has_machine && !is_repo(self.checkout.as_ref(), cx) && !self.has_repositories(cx);
        if self.place.thread.is_some() || says_only {
            let full = self.place.cwd().unwrap_or_default().to_owned();
            if self.shows == Shows::WorkspaceRow {
                let content = row::content(row::icon(icon, theme), label, theme)
                    .children(has_machine.then(|| row::icon(folder, theme)));
                return row::plain("thread-workspace-row", content)
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .into_any_element();
            }
            return h_flex()
                .id("thread-workspace")
                .min_w_0()
                .max_w(px(180.))
                .gap_1()
                .px_1()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(Icon::new(icon).size(px(14.)))
                .child(div().min_w_0().truncate().child(label))
                .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                .into_any_element();
        }
        let trigger = if self.shows == Shows::WorkspaceRow {
            let content = row::content(row::icon(icon, theme), label.clone(), theme)
                .children(has_machine.then(|| row::icon(folder, theme)))
                .child(row::icon(IconName::ChevronDown, theme));
            row::button("thread-workspace-row", label, content)
        } else {
            KitButton::new("thread-workspace")
                .icon(icon)
                .label(label)
                .ghost()
                .xsmall()
        };
        let menu = self.workspaces.as_ref().map(|(menu, _)| menu.clone());
        let id = if self.shows == Shows::WorkspaceRow {
            "thread-workspace-row-menu"
        } else {
            "thread-workspace-menu"
        };
        // As the menu button of the kit does it: the menu takes the keys and closes itself.
        let popover = Popover::new(id)
            .appearance(false)
            .overlay_closable(false)
            .trigger(trigger)
            .open(menu.is_some())
            .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                this.open_workspaces(*open, window, cx);
            }))
            .when_some(menu.as_ref(), |popover, menu| {
                popover.track_focus(&menu.focus_handle(cx))
            })
            .content(move |_, _, _| div().children(menu.clone()));
        div()
            .min_w_0()
            .when(self.shows == Shows::WorkspaceRow, |area| area.w_full())
            .child(popover)
            .into_any_element()
    }

    /// The "Workspace" rows of a menu.
    fn workspace_items(menu: PopupMenu, view: &Entity<Self>, cx: &App) -> PopupMenu {
        let this = view.read(cx);
        let choice = |label: String, icon: IconName, checked: bool, next: Choice| {
            let view = view.clone();
            PopupMenuItem::new(label)
                .icon(icon)
                .checked(checked)
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.choose(next.clone(), cx));
                })
        };
        let current = if this.place.worktree_path.is_some() {
            choice(
                strings::CURRENT_WORKTREE.to_owned(),
                IconName::FolderGit,
                true,
                Choice::Stay,
            )
        } else {
            choice(
                strings::CURRENT_CHECKOUT.to_owned(),
                IconName::Folder,
                !this.place.new_worktree,
                Choice::Checkout,
            )
        };
        let menu = menu.label(strings::WORKSPACE).item(current).item(choice(
            strings::NEW_WORKTREE.to_owned(),
            IconName::FolderGit2,
            this.place.new_worktree,
            Choice::NewWorktree,
        ));
        match this.previous(cx) {
            None => menu,
            Some((path, branch)) => {
                let label = match &branch {
                    Some(branch) => strings::PREVIOUS_WORKTREE_ON.replace("{branch}", branch),
                    None => strings::PREVIOUS_WORKTREE.to_owned(),
                };
                menu.item(choice(
                    label,
                    IconName::FolderGit,
                    false,
                    Choice::Previous(path, branch),
                ))
            }
        }
    }

    fn choose(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.looking_for_base = false;
        self.change_new_thread(cx, |next| match choice {
            Choice::Stay => {}
            Choice::Checkout => {
                next.new_worktree = Some(false);
                next.worktree_path = None;
            }
            Choice::NewWorktree => {
                next.new_worktree = Some(true);
                next.worktree_path = None;
                next.branch = None;
            }
            Choice::Previous(path, branch) => {
                next.new_worktree = Some(false);
                next.worktree_path = Some(path);
                next.branch = branch;
            }
        });
    }

    /// `resolveBranchTriggerLabel`
    fn branch_label(&self, cx: &App) -> String {
        match self.branch(cx) {
            None => strings::SELECT_REF.to_owned(),
            Some(branch) if self.picks_base() => base_label(&branch, self.place.start_from_origin),
            Some(branch) => branch,
        }
    }

    /// The lines under the list: how much of it is loaded, and why some refs cannot be picked.
    fn picker_notes(&self) -> Vec<String> {
        let Some(picker) = &self.picker else {
            return Vec::new();
        };
        let Some(page) = &picker.page else {
            return vec![strings::LOADING_REFS.to_owned()];
        };
        let mut notes = Vec::new();
        if page.refs.iter().any(|item| self.is_blocked(item)) {
            notes.push(strings::TURN_IS_RUNNING.to_owned());
        }
        if picker.loading_more {
            notes.push(strings::LOADING_MORE_REFS.to_owned());
        } else if page.next_cursor.is_some() {
            notes.push(
                strings::SHOWING_REFS
                    .replace("{shown}", &page.refs.len().to_string())
                    .replace("{total}", &page.total_count.to_string()),
            );
        }
        notes
    }

    fn render_branch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.branch_label(cx);
        let picker = self.picker.as_ref().map(|picker| picker.view.clone());
        let notes = self.picker_notes();
        let origin = self.picks_base().then_some(self.place.start_from_origin);
        let (view, branch) = (cx.entity(), self.branch(cx));
        let trigger = if self.shows == Shows::BranchRow {
            let theme = Theme::installed(cx);
            let content = row::content(row::icon(IconName::GitBranch, theme), label.clone(), theme)
                .child(row::icon(IconName::ChevronDown, theme));
            row::button("thread-branch-row", label.clone(), content)
        } else {
            KitButton::new("thread-branch-button")
                .icon(IconName::GitBranch)
                .label(label.clone())
                .ghost()
                .xsmall()
                .max_w(px(220.))
        }
        .tooltip(label)
        .disabled(self.busy);
        div()
            .id("thread-branch-area")
            .min_w_0()
            .when(self.shows == Shows::BranchRow, |area| area.w_full())
            .child(
                Popover::new("thread-branch")
                    // A row of the details is as wide as the others, its arrow at the end.
                    .when(self.shows == Shows::BranchRow, |popover| {
                        popover.trigger_style(StyleRefinement::default().w_full())
                    })
                    .trigger(trigger)
                    .open(picker.is_some())
                    .on_open_change(cx.listener(|this, open: &bool, window, cx| {
                        this.open_picker(*open, window, cx);
                    }))
                    .content(move |_, _, cx| {
                        let theme = Theme::installed(cx);
                        let view = view.clone();
                        v_flex()
                            .gap_2()
                            .children(picker.clone())
                            .children(origin.map(|checked| {
                                h_flex()
                                    .id("start-from-remote")
                                    .justify_between()
                                    .px_2()
                                    .tooltip(|window, cx| {
                                        Tooltip::new(strings::START_FROM_REMOTE_DETAIL)
                                            .build(window, cx)
                                    })
                                    .child(strings::START_FROM_REMOTE)
                                    .child(
                                        Switch::new("start-from-remote-switch")
                                            .aria_label(strings::START_FROM_REMOTE_LABEL)
                                            .size(SwitchSize::Sm)
                                            .checked(checked)
                                            .on_change(move |on, _, cx| {
                                                let on = *on;
                                                view.update(cx, |this, cx| {
                                                    this.change_new_thread(cx, |next| {
                                                        next.start_from_origin = on;
                                                    });
                                                });
                                            }),
                                    )
                            }))
                            .children(notes.iter().map(|note| {
                                div()
                                    .px_2()
                                    .text_xs()
                                    .text_color(theme.colors.muted_foreground)
                                    .child(note.clone())
                            }))
                    }),
            )
            .context_menu(move |menu, _, _| {
                let Some(branch) = branch.clone() else {
                    return menu;
                };
                menu.item(
                    PopupMenuItem::new(strings::COPY_BRANCH)
                        .icon(IconName::Copy)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(branch.clone()));
                        }),
                )
            })
    }
}

/// What the workspace menu can choose for a new thread.
#[derive(Clone, Debug)]
enum Choice {
    Stay,
    Checkout,
    NewWorktree,
    Previous(String, Option<String>),
}

/// `resolveBranchTriggerLabel` for the branch that a new worktree starts from.
pub fn base_label(branch: &str, from_remote: bool) -> String {
    let text = if from_remote {
        strings::FROM_REMOTE
    } else {
        strings::FROM
    };
    text.replace("{branch}", branch)
}

/// What the server calls the machine it runs on.
fn machine_name(cx: &App) -> Option<String> {
    let config = Live::get(cx).and_then(Live::server_config)?;
    let name = config.pointer("/environment/label")?.as_str()?;
    Some(name.to_owned())
}

fn is_repo(checkout: Option<&Entity<Checkout>>, cx: &App) -> bool {
    let local = checkout.and_then(|checkout| checkout.read(cx).local());
    local.is_some_and(|local| local.is_repo)
}

pub fn read_page(answer: Value) -> Option<RefPage> {
    serde_json::from_value(answer).ok()
}

impl Render for BranchBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        // Without a repository there is neither a branch nor a worktree to choose.
        let is_repo = is_repo(self.checkout.as_ref(), cx);
        let shown = !self.place.is_scratch() && (is_repo || self.has_repositories(cx));
        let workspace = shown && self.shows != Shows::BranchRow;
        let branch = shown && is_repo && self.shows != Shows::WorkspaceRow;
        // The details put the machine into the workspace's row.
        let in_row = self.shows == Shows::WorkspaceRow && self.machines.is_shown();
        let machine = (self.shows == Shows::Strip)
            .then(|| self.render_machine(&theme, cx))
            .flatten();
        let repositories = self.repositories.clone();
        let repositories = repositories.filter(|_| shown && self.place.new_worktree);
        if let Some(repositories) = &repositories {
            repositories.update(cx, |view, cx| view.names_base(!is_repo, cx));
        }
        let base = self.place.project.as_ref().filter(|_| !is_repo);
        let base = base.map(|project| repositories::base_branch(project.id(), cx));
        let base = base.filter(|_| repositories.is_some()).map(|base| {
            if base.is_empty() {
                words::FROM_OWN_DEFAULT.to_owned()
            } else {
                words::FROM_BRANCH.replace("{branch}", &base)
            }
        });
        let strip = self.shows == Shows::Strip;
        // A thread that was sent only says where it works.
        if strip && self.place.thread.is_some() {
            let status = self.render_status(&theme, cx);
            let Some(machine) = machine else {
                return status.unwrap_or_else(|| Empty.into_any_element());
            };
            let row = h_flex().w_full().min_w_0().justify_center().gap_2();
            return row.child(machine).children(status).into_any_element();
        }
        if strip && !shown && machine.is_none() {
            return Empty.into_any_element();
        }
        // The details say which machine a plain folder is on, too.
        if !shown && self.shows == Shows::WorkspaceRow && machine_name(cx).is_some() {
            return self.render_workspace(&theme, cx);
        }
        let bar = h_flex()
            .min_w_0()
            .w_full()
            .when(strip, |bar| {
                bar.px_2().text_color(theme.colors.muted_foreground)
            })
            .gap_1()
            .text_sm()
            .children(machine)
            .when(workspace || in_row, |bar| {
                bar.child(if self.shows == Shows::WorkspaceRow {
                    self.render_run_row(&theme, workspace, cx)
                } else {
                    self.render_workspace(&theme, cx)
                })
            })
            .children(repositories)
            .children(base.map(|base| {
                div()
                    .min_w_0()
                    .truncate()
                    .px_1()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(base)
            }))
            .when(branch, |bar| {
                bar.child(
                    div()
                        .min_w_0()
                        .when(strip, |end| end.ml_auto())
                        .child(self.render_branch(cx)),
                )
            });
        bar.into_any_element()
    }
}
