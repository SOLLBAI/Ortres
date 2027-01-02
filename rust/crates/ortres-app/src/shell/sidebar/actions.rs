//! What the menus and buttons of the sidebar do (`Sidebar.tsx`, `useThreadActions.ts`).

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use ortres_client::store::Row;
use ortres_client::thread_sort::{SidebarThreadSortOrder, sort_threads};
use ortres_paths::normalize_project_path_for_comparison;
use ortres_shared::project_settings::resolve_worktree_cleanup;
use ortres_shared::thread_links::{ScopedThreadRef, hosted_thread_link};
use serde_json::{Value, json};

use super::commands::{Op, can_reorder, plan_reorder, top_of_pinned_order_key};
use super::list::{Entry as Listed, Kind};
use super::menu::{BulkMenu, Entry, Pick, ThreadMenu, bulk_entries, thread_entries};
use super::model::{self, Section, field};
use super::{Rename, RenameGroup, SidebarView, Undo, UndoStep, groups, snooze, strings};
use crate::data::{DataError, ORCHESTRATION_OPERATE, SOURCE_CONTROL_WRITE};
use crate::live::call_in;
use crate::live::commands::{
    Question, ask, ask_either, detach_sessions_in, dispatch_in, holds, notify, notify_failure,
    reason, twelve_hour,
};
use crate::screens::snooze::{SnoozeForm, iso_from_ms};
use crate::shell::navigate;
use crate::ui::input::input_state;

const UNDO_TIME: Duration = Duration::from_secs(5);

/// The snooze command for a preset or custom wake time.
fn snooze_op(until_ms: i64) -> Op {
    let indefinite = until_ms == snooze::INDEFINITE_UNTIL_MS;
    let until = if indefinite {
        snooze::INDEFINITE_UNTIL.to_owned()
    } else {
        iso_from_ms(until_ms)
    };
    Op::Snooze { until, indefinite }
}

/// A worktree that goes with its thread, and the project it belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub project_root: String,
}

fn is_side_chat_of(thread: &Row, parent: &str) -> bool {
    thread.get("lineage").is_some_and(|lineage| {
        lineage.get("sideChat") == Some(&Value::Bool(true))
            && field(lineage, "parentThreadId") == Some(parent)
    })
}

/// `getOrphanedWorktreePathForThread`, for a delete that also takes `deleted` and the thread's
/// side chats.
pub fn orphaned_worktree<'a>(
    threads: &'a [Row],
    id: &str,
    deleted: &HashSet<String>,
) -> Option<&'a str> {
    let thread = threads.iter().find(|thread| thread.id() == id)?;
    let path = thread.str("worktreePath").map(str::trim)?;
    let key = normalize_project_path_for_comparison(path);
    let shared = threads.iter().any(|other| {
        other.id() != id
            && !deleted.contains(other.id())
            && !is_side_chat_of(other, id)
            && other
                .str("worktreePath")
                .is_some_and(|other| normalize_project_path_for_comparison(other) == key)
    });
    (!path.is_empty() && !shared).then_some(path)
}

/// Whether the server's answer lets deleting `id` offer to remove the worktree: Ortres must
/// manage the folder, and no surviving thread may use it.
pub fn may_remove_worktree(answer: &Value, id: &str, going: &HashSet<String>) -> bool {
    answer.get("managed") == Some(&Value::Bool(true))
        && answer
            .get("threadIds")
            .and_then(Value::as_array)
            .is_some_and(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .all(|other| other == id || going.contains(other))
            })
}

/// `formatWorktreePathForDisplay`
pub fn worktree_name(path: &str) -> &str {
    let name = path.trim().trim_end_matches(['/', '\\']);
    match name.rsplit(['/', '\\']).next() {
        Some(name) if !name.is_empty() => name,
        _ => path,
    }
}

/// `isWorktreeLocalChangesError`
pub fn has_local_changes(message: &str) -> bool {
    message
        .to_lowercase()
        .contains("contains modified or untracked files")
}

/// Opens the settings of `project`, or of the first project without one.
pub(crate) fn project_settings(project: Option<&str>, cx: &mut App) {
    match project {
        Some(id) => navigate(format!("/settings/projects?project={}", encode(id)), cx),
        None => navigate("/settings/projects", cx),
    }
}

/// `encodeURIComponent`, for the query of an address.
pub fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

impl SidebarView {
    pub(super) fn can_operate(&self, cx: &App) -> bool {
        self.fixed_time || holds(cx, ORCHESTRATION_OPERATE)
    }

    pub(super) fn capability(&self, name: &str) -> bool {
        let capabilities = self.config.as_ref().and_then(|config| {
            config
                .get("environment")?
                .get("capabilities")?
                .get(name)
                .cloned()
        });
        capabilities == Some(Value::Bool(true))
    }

    fn is_scratch(&self, project: &Row) -> bool {
        let root = self
            .config
            .as_ref()
            .and_then(|config| field(config, "scratchWorkspaceRoot"));
        project.get("isScratch") == Some(&Value::Bool(true))
            || root.is_some_and(|root| {
                let folder = project.str("workspaceRoot").unwrap_or_default();
                normalize_project_path_for_comparison(root)
                    == normalize_project_path_for_comparison(folder)
            })
    }

    pub(super) fn can_pin_projects(&self, cx: &App) -> bool {
        self.capability("projectOrganization") && self.can_operate(cx)
    }

    fn folder_of(&self, thread: &Row) -> Option<(String, String)> {
        let project = self.project(thread.str("projectId")?)?;
        let key = groups::logical_key(project, self.settings.separate_projects);
        self.list
            .projects
            .iter()
            .find(|(held, _)| *held == key)
            .cloned()
    }

    /// The menu of `id`, or of every chosen thread when it is one of several.
    pub(super) fn thread_menu(&self, id: &str, cx: &App) -> Vec<Entry> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let presets = snooze::presets(
            self.config_of(id),
            self.now_ms,
            twelve_hour(&self.preferences),
        );
        let requests = model::subagent_requests(&snapshot.threads);
        let can_snooze = |thread: &Row| {
            let request = requests.get(thread.id()).copied();
            model::can_snooze(thread, request, self.now_ms)
        };
        let targets = self.targets(id);
        if targets.len() > 1 {
            let threads: Vec<&Row> = targets.iter().filter_map(|id| self.thread(id)).collect();
            let count = |test: &dyn Fn(&Row) -> bool| threads.iter().filter(|it| test(it)).count();
            return bulk_entries(&BulkMenu {
                can_operate: self.can_operate(cx),
                config_loaded: self.settings.loaded,
                count: threads.len(),
                pinned: count(&|it| it.str("pinnedAt").is_some()),
                unsettled: count(&|it| it.str("settledOverride") != Some("settled")),
                can_snooze: self.settings.loaded && threads.iter().all(|it| can_snooze(it)),
                regeneratable: count(&|it| it.get("titleRegeneration").is_none_or(Value::is_null)),
                presets,
            });
        }
        self.menu_of(id, false, presets, cx)
    }

    /// The menu in the header of the thread's own page, which can search it.
    pub fn header_menu(&self, id: &str, cx: &App) -> Vec<Entry> {
        let presets = snooze::presets(
            self.config_of(id),
            self.now_ms,
            twelve_hour(&self.preferences),
        );
        self.menu_of(id, true, presets, cx)
    }

    fn menu_of(
        &self,
        id: &str,
        can_find: bool,
        presets: Vec<snooze::Preset>,
        cx: &App,
    ) -> Vec<Entry> {
        let (Some(snapshot), Some(thread)) = (self.snapshot(), self.thread(id)) else {
            return Vec::new();
        };
        let requests = model::subagent_requests(&snapshot.threads);
        let running = !model::can_archive(thread);
        let project = self.folder_of(thread);
        let current_project = thread.str("projectId");
        let has_worktree = thread.str("worktreePath").is_some();
        let move_targets = snapshot
            .projects
            .iter()
            .filter(|project| {
                project.str("archivedAt").is_none()
                    && (Some(project.id()) != current_project || has_worktree)
            })
            .map(|project| {
                (
                    project.id().to_owned(),
                    project.str("title").unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let group_of = |row: &Row| {
            let group = row.get("group").filter(|group| !group.is_null())?;
            Some((
                field(group, "id")?.to_owned(),
                field(group, "name")?.to_owned(),
            ))
        };
        let group = group_of(thread);
        let mut groups: Vec<(String, String)> =
            snapshot.threads.iter().filter_map(group_of).collect();
        groups.sort_by(|a, b| {
            a.1.to_lowercase()
                .cmp(&b.1.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });
        groups.dedup();
        thread_entries(&ThreadMenu {
            can_operate: self.can_operate(cx),
            can_find,
            can_rename: can_find || self.query(cx).is_empty(),
            branch: thread.str("branch").map(str::to_owned),
            project: project.map(|(key, title)| (title, self.scope == [key])),
            config_loaded: self.settings.loaded,
            pinned: thread.str("pinnedAt").is_some(),
            settled: thread.str("settledOverride") == Some("settled"),
            snoozed: model::snoozed_until(thread, requests.get(id).copied(), self.now_ms).is_some(),
            can_snooze: model::can_snooze(thread, requests.get(id).copied(), self.now_ms),
            auto_settle: self
                .capability("threadAutoSettleOptOut")
                .then(|| thread.str("autoSettleDisabledAt").is_none()),
            regenerating: thread
                .get("titleRegeneration")
                .is_some_and(|it| !it.is_null()),
            running,
            has_completed_run: model::has_completed_run(thread),
            can_turn_into_project: self.capability("threadProjectFromScratch")
                && thread.str("worktreePath").is_some()
                && thread
                    .str("projectId")
                    .and_then(|id| self.project(id))
                    .is_some_and(|project| self.is_scratch(project)),
            move_targets,
            presets,
            group,
            groups,
        })
    }

    /// The threads an action on `id` changes.
    fn targets(&self, id: &str) -> Vec<String> {
        if self.selected.len() > 1 && self.selected.iter().any(|held| held == id) {
            self.selected.clone()
        } else {
            vec![id.to_owned()]
        }
    }

    #[cfg(test)]
    pub(crate) fn choose(&mut self, ids: &[&str]) {
        self.selected = ids.iter().map(|id| (*id).to_owned()).collect();
    }

    pub(crate) fn pick(
        &mut self,
        id: &str,
        pick: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = self.targets(id);
        if pick == Pick::SnoozeCustom {
            self.ask_snooze_time(targets, window, cx);
            return;
        }
        match &pick {
            Pick::NewGroup => {
                self.start_new_group(targets, window, cx);
                return;
            }
            Pick::RenameGroup { id: group_id, name } => {
                let ids = self.group_threads(group_id);
                self.start_rename_group(group_id, name, ids, window, cx);
                return;
            }
            Pick::RemoveGroup { id: group_id } => {
                let handle = window.window_handle();
                for thread_id in self.group_threads(group_id) {
                    self.send(&thread_id, Op::LeaveGroup, handle, cx);
                }
                return;
            }
            _ => {}
        }
        if targets.len() > 1 {
            self.selected.clear();
            cx.notify();
            if pick == Pick::Delete {
                self.ask_delete(targets, window, cx);
                return;
            }
            // Threads put away together are no place to move on to.
            match &pick {
                Pick::Settle => {
                    self.park(&targets, None, window.window_handle(), cx);
                    return;
                }
                Pick::Snooze { until_ms } => {
                    self.park(
                        &targets,
                        Some(snooze_op(*until_ms)),
                        window.window_handle(),
                        cx,
                    );
                    return;
                }
                _ => {}
            }
        }
        for id in targets {
            self.pick_one(&id, pick.clone(), window, cx);
        }
    }

    /// Opens the custom snooze dialog for these threads.
    fn ask_snooze_time(
        &mut self,
        targets: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.weak_entity();
        SnoozeForm::open(
            move |until, window, cx| {
                let handle = window.window_handle();
                let _ = view.update(cx, |this, cx| {
                    if targets.len() > 1 {
                        this.selected.clear();
                        cx.notify();
                    }
                    this.park(
                        &targets,
                        Some(Op::Snooze {
                            until: until.clone(),
                            indefinite: false,
                        }),
                        handle,
                        cx,
                    );
                });
            },
            window,
            cx,
        );
    }

    /// Snoozes these threads until `until`, or settles those that are not yet.
    fn park(
        &mut self,
        ids: &[String],
        snooze: Option<Op>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        for id in ids {
            let op = match snooze.clone() {
                Some(op) => op,
                None if self
                    .thread(id)
                    .is_none_or(|it| it.str("settledOverride") == Some("settled")) =>
                {
                    continue;
                }
                None => Op::Settle,
            };
            self.send_leaving(id, op, ids, window, cx);
        }
    }

    /// Where to go when the open thread `id` is settled or snoozed: the next one in the list
    /// that is neither, else a new thread of its project (`planForwardNavigation`).
    fn next_after(&self, id: &str, leaving: &[String]) -> Option<String> {
        if self.open_thread.as_deref() != Some(id) {
            return None;
        }
        let listed: Vec<(&str, Section)> = self
            .list
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Listed::Thread { row, .. } => Some((row.id.as_str(), row.section)),
                _ => None,
            })
            .collect();
        let next = listed
            .iter()
            .position(|(held, _)| *held == id)
            .and_then(|at| {
                let after = listed[at + 1..].iter().chain(&listed[..at]);
                after.copied().find(|(held, section)| {
                    !matches!(section, Section::Settled | Section::Snoozed)
                        && !leaving.iter().any(|left| left == held)
                })
            });
        if let Some((next, _)) = next {
            return Some(format!("/{}/{next}", self.environment_of(next)));
        }
        Some(
            match self.thread(id).and_then(|thread| thread.str("projectId")) {
                Some(project) => format!(
                    "/new?project={}&environment={}",
                    encode(project),
                    encode(&self.environment_of(project))
                ),
                None => "/".to_owned(),
            },
        )
    }

    /// Changes only `id`, whatever else is chosen in the list.
    pub fn pick_one(&mut self, id: &str, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(id).cloned() else {
            return;
        };
        let title = thread.str("title").unwrap_or_default();
        let handle = window.window_handle();
        let copy = |text: Option<&str>, cx: &mut App| {
            if let Some(text) = text {
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            }
        };
        match pick {
            Pick::Pin => {
                let threads = self.snapshot().map(|snapshot| &snapshot.threads);
                let order_key = threads.and_then(|threads| top_of_pinned_order_key(threads));
                self.send(id, Op::Pin { order_key }, handle, cx);
            }
            Pick::Unpin if thread.str("pinnedAt").is_none() => {}
            Pick::Unpin if self.preference("confirmThreadUnpin", false) => {
                let question = Question {
                    title: strings::ASK_UNPIN.replace("{title}", title).into(),
                    description: strings::ASK_UNPIN_DETAIL.into(),
                    confirm: strings::UNPIN.into(),
                    destructive: false,
                };
                self.ask_then_send(id, Op::Unpin, question, window, cx);
            }
            Pick::Unpin => self.send(id, Op::Unpin, handle, cx),
            Pick::Settle if thread.str("settledOverride") == Some("settled") => {}
            Pick::Settle => self.send(id, Op::Settle, handle, cx),
            Pick::Unsettle => self.send(id, Op::Unsettle, handle, cx),
            Pick::Snooze { until_ms } => {
                self.send(id, snooze_op(until_ms), handle, cx);
            }
            Pick::Wake => self.send(id, Op::Unsnooze, handle, cx),
            Pick::Rename => self.start_rename(id, window, cx),
            Pick::OpenInNewWindow => {
                let path = format!("/{}/{id}", self.environment_of(id));
                crate::app::popout::open(path, cx);
            }
            Pick::SetGroup { id: group_id, name } => {
                self.send(
                    id,
                    Op::SetGroup {
                        id: group_id.clone(),
                        name: name.clone(),
                    },
                    handle,
                    cx,
                );
            }
            Pick::LeaveGroup => self.send(id, Op::LeaveGroup, handle, cx),
            Pick::NewGroup | Pick::RenameGroup { .. } | Pick::RemoveGroup { .. } => {}
            Pick::RegenerateTitle => {
                if thread.get("titleRegeneration").is_none_or(Value::is_null) {
                    self.send(id, Op::RegenerateTitle, handle, cx);
                }
            }
            Pick::MarkUnread => self.send(id, Op::MarkUnread, handle, cx),
            Pick::AutoSettle(enabled) => self.send(id, Op::AutoSettle { enabled }, handle, cx),
            Pick::Archive if self.preference("confirmThreadArchive", false) => {
                let question = Question {
                    title: strings::ASK_ARCHIVE.replace("{title}", title).into(),
                    description: SharedString::default(),
                    confirm: strings::ARCHIVE.into(),
                    destructive: false,
                };
                self.ask_then_send(id, Op::Archive, question, window, cx);
            }
            Pick::Archive => self.send(id, Op::Archive, handle, cx),
            Pick::Delete => self.ask_delete(vec![id.to_owned()], window, cx),
            Pick::FilterByProject => {
                if let Some((key, _)) = self.folder_of(&thread) {
                    let only_this = self.scope == [key.clone()];
                    self.set_scope(if only_this { Vec::new() } else { vec![key] }, cx);
                }
            }
            Pick::ProjectSettings => project_settings(thread.str("projectId"), cx),
            Pick::TurnIntoProject => {
                let payload = json!({ "threadId": id });
                call_in(
                    cx,
                    Some(self.environment_of(id)),
                    "projects.createFromThread",
                    payload,
                    move |_, answer, cx| match answer {
                        Ok(_) => {
                            notify(handle, Notification::success(strings::PROJECT_CREATED), cx)
                        }
                        Err(error) => notify_failure(handle, strings::FAILED_TURN, &error, cx),
                    },
                );
            }
            Pick::MoveToProject { project_id } => {
                let command = json!({
                    "type": "thread.workspace.move",
                    "threadId": id,
                    "projectId": project_id,
                    "worktreePath": null,
                    "expectedProjectId": thread.str("projectId").unwrap_or_default(),
                    "expectedWorktreePath": thread.get("worktreePath").cloned().unwrap_or(Value::Null),
                });
                dispatch_in(
                    cx,
                    Some(self.environment_of(id)),
                    command,
                    move |_, answer, cx| {
                        if let Err(error) = answer {
                            notify_failure(handle, strings::FAILED_MOVE, &error, cx);
                        }
                    },
                );
            }
            Pick::CopyPath => {
                let project = thread.str("projectId").and_then(|id| self.project(id));
                let path = thread
                    .str("worktreePath")
                    .or_else(|| project?.str("workspaceRoot"));
                if path.is_none() {
                    window.push_notification(
                        Notification::error(strings::NO_PATH_DETAIL).title(strings::NO_PATH),
                        cx,
                    );
                }
                copy(path, cx);
            }
            Pick::CopyBranch => copy(thread.str("branch"), cx),
            Pick::CopyThreadId => copy(Some(id), cx),
            Pick::CopyThread => {
                let reference = ScopedThreadRef {
                    environment_id: self.environment_of(id),
                    thread_id: id.to_owned(),
                };
                if let Ok(link) = hosted_thread_link(&reference, None) {
                    copy(Some(&link), cx);
                    window.push_notification(Notification::success(strings::THREAD_COPIED), cx);
                }
            }
            Pick::NewThreadOnBranch => self.new_thread(Some(&thread), cx),
            Pick::Find | Pick::NewThread | Pick::PinProject(_) => {}
            Pick::SnoozeCustom => self.ask_snooze_time(vec![id.to_owned()], window, cx),
        }
    }

    /// A shortcut about the threads of the list or the open one. `false` for any other command.
    pub(crate) fn run_command(
        &mut self,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let listed: Vec<String> = self
            .list
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Listed::Thread { row, .. } => Some(row.id.clone()),
                _ => None,
            })
            .collect();
        let open = self.open_thread.clone();
        let at = open
            .as_deref()
            .and_then(|open| listed.iter().position(|id| id == open));
        let target = match command {
            "thread.previous" => match (&open, at) {
                (None, _) => listed.last(),
                (_, Some(at)) => at.checked_sub(1).and_then(|at| listed.get(at)),
                _ => None,
            },
            "thread.next" => match (&open, at) {
                (None, _) => listed.first(),
                (_, Some(at)) => listed.get(at + 1),
                _ => None,
            },
            "thread.undo" => {
                self.take_back(window.window_handle(), cx);
                return true;
            }
            "thread.pin" | "thread.settle" | "thread.copyReference" | "thread.regenerateTitle" => {
                if let Some(id) = open
                    && let Some(thread) = self.thread(&id)
                    && (command == "thread.copyReference" || self.can_operate(cx))
                {
                    let pick = match command {
                        "thread.pin" if thread.str("pinnedAt").is_some() => Pick::Unpin,
                        "thread.pin" => Pick::Pin,
                        "thread.settle" if thread.str("settledOverride") == Some("settled") => {
                            Pick::Unsettle
                        }
                        "thread.settle" => Pick::Settle,
                        "thread.copyReference" => Pick::CopyThread,
                        _ => Pick::RegenerateTitle,
                    };
                    self.pick_one(&id, pick, window, cx);
                }
                return true;
            }
            _ => match command
                .strip_prefix("thread.jump.")
                .and_then(|number| number.parse::<usize>().ok())
            {
                Some(number) => number.checked_sub(1).and_then(|at| listed.get(at)),
                None => return false,
            },
        };
        if let Some(id) = target.cloned() {
            self.open(&id, cx);
        }
        true
    }

    /// Opens a new thread, on the project and checkout of `beside` when there is one.
    pub(super) fn new_thread(&mut self, beside: Option<&Row>, cx: &mut Context<Self>) {
        let mut path = "/new".to_owned();
        let project = beside.and_then(|thread| thread.str("projectId"));
        if let Some(project) = project {
            path.push_str(&format!("?project={}", encode(project)));
            path.push_str(&format!(
                "&environment={}",
                encode(&self.environment_of(project))
            ));
            for (name, key) in [("branch", "branch"), ("worktreePath", "worktreePath")] {
                if let Some(value) = beside.and_then(|thread| thread.str(key)) {
                    path.push_str(&format!("&{name}={}", encode(value)));
                }
            }
        }
        navigate(path, cx);
    }

    pub(super) fn pick_project(
        &mut self,
        project_ids: &[String],
        root: &str,
        pick: &Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match pick {
            Pick::NewThread => match project_ids.first() {
                Some(id) => {
                    let environment = encode(&self.environment_of(id));
                    let project = encode(id);
                    navigate(
                        format!("/new?project={project}&environment={environment}"),
                        cx,
                    );
                }
                None => navigate("/new", cx),
            },
            Pick::CopyPath => cx.write_to_clipboard(ClipboardItem::new_string(root.to_owned())),
            Pick::ProjectSettings => {
                project_settings(project_ids.first().map(String::as_str), cx);
            }
            Pick::PinProject(pinned) => {
                let (pinned, handle) = (*pinned, window.window_handle());
                for id in project_ids {
                    let command = json!({
                        "type": "project.update",
                        "commandId": crate::live::commands::new_id(),
                        "projectId": id,
                        "pinned": pinned,
                    });
                    let owner = Some(self.environment_of(id));
                    call_in(
                        cx,
                        owner,
                        "projects.mutate",
                        command,
                        move |_, answer, cx| {
                            if let Err(error) = answer {
                                let title = if pinned {
                                    strings::FAILED_PIN_PROJECT
                                } else {
                                    strings::FAILED_UNPIN_PROJECT
                                };
                                notify_failure(handle, title, &error, cx);
                            }
                        },
                    );
                }
            }
            _ => {}
        }
    }

    fn ask_then_send(
        &self,
        id: &str,
        op: Op,
        question: Question,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (view, id) = (cx.weak_entity(), id.to_owned());
        ask(window, cx, question, move |window, cx| {
            let handle = window.window_handle();
            let _ = view.update(cx, |this, cx| this.send(&id, op.clone(), handle, cx));
        });
    }

    /// Drops `moved_id` onto `over_id` in the pinned or active section and writes the new order
    /// keys. Search results, folders' active rows and the Working shelf do not reorder.
    pub(super) fn drop_thread(
        &mut self,
        moved_id: &str,
        over_id: &str,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        if moved_id == over_id || !self.can_operate(cx) {
            return;
        }
        let searching = !self.query(cx).is_empty();
        let working_shelf = self.preference("sidebarWorkingShelfEnabled", true);
        let section_of = |id: &str| {
            self.list.entries.iter().find_map(|entry| match entry {
                Listed::Thread { row, kind, .. }
                    if row.id.as_str() == id && *kind == Kind::Card =>
                {
                    Some(row.section)
                }
                _ => None,
            })
        };
        let Some(section) = section_of(moved_id) else {
            return;
        };
        if !can_reorder(section, searching, self.settings.flat, working_shelf) {
            return;
        }
        let capability = match section {
            Section::Pinned => "threadPinReorder",
            Section::Active => "threadActiveReorder",
            Section::Snoozed | Section::Settled => return,
        };
        if !self.capability(capability) {
            return;
        }
        let ordered: Vec<String> = self
            .list
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Listed::Thread { row, kind, .. }
                    if row.section == section && *kind == Kind::Card =>
                {
                    Some(row.id.clone())
                }
                _ => None,
            })
            .collect();
        if !ordered.iter().any(|id| id.as_str() == over_id) {
            return;
        }
        let key_field = match section {
            Section::Pinned => "pinOrderKey",
            Section::Active => "activeOrderKey",
            Section::Snoozed | Section::Settled => return,
        };
        let assignments = {
            let Some(snapshot) = self.snapshot() else {
                return;
            };
            let keys: Vec<(String, Option<String>)> = snapshot
                .threads
                .iter()
                .map(|row| (row.id().to_owned(), row.str(key_field).map(str::to_owned)))
                .collect();
            plan_reorder(&ordered, &keys, moved_id, over_id)
        };
        for assignment in assignments {
            let op = match section {
                Section::Pinned => Op::ReorderPin {
                    order_key: assignment.order_key,
                },
                Section::Active => Op::ReorderActive {
                    order_key: assignment.order_key,
                },
                Section::Snoozed | Section::Settled => return,
            };
            self.send(&assignment.id, op, window, cx);
        }
    }

    /// Sends one change, and offers to take it back once the server has it.
    pub fn send(&mut self, id: &str, op: Op, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.send_leaving(id, op, &[], window, cx);
    }

    fn send_leaving(
        &mut self,
        id: &str,
        op: Op,
        leaving: &[String],
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        // Worked out before the change, which moves the thread in the list.
        let onward = matches!(op, Op::Settle | Op::Snooze { .. })
            .then(|| self.next_after(id, leaving))
            .flatten();
        let undo = self.thread(id).and_then(|thread| op.undo(thread));
        let id = id.to_owned();
        let owner = Some(self.environment_of(&id));
        dispatch_in(
            cx,
            owner,
            op.payload(&id),
            move |this, answer, cx| match answer {
                Ok(_) => {
                    if op == Op::Archive && this.open_thread.as_deref() == Some(id.as_str()) {
                        navigate("/new", cx);
                    }
                    // Unless the user went elsewhere meanwhile.
                    if let Some(path) = onward
                        && this.open_thread.as_deref() == Some(id.as_str())
                    {
                        navigate(path, cx);
                    }
                    if let Some((word, step)) = undo {
                        this.offer_undo(
                            word,
                            UndoStep::Thread {
                                id: id.clone(),
                                op: step,
                            },
                            cx,
                        );
                    }
                }
                Err(error) => notify_failure(window, op.failure(), &error, cx),
            },
        );
    }

    /// Discards a draft from the sidebar, offering Undo in the footer.
    pub(super) fn discard_draft(
        &mut self,
        environment: &str,
        thread: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let discarded = crate::screens::thread::composer::state::discard_with_undo(
            environment,
            thread,
            window,
            cx,
        );
        if let Some(discarded) = discarded {
            self.offer_undo(strings::DISCARDED, UndoStep::Draft(discarded), cx);
        }
        cx.notify();
    }

    fn offer_undo(&mut self, word: &'static str, step: UndoStep, cx: &mut Context<Self>) {
        self.offer_undo_steps(word, vec![step], cx);
    }

    fn offer_undo_steps(
        &mut self,
        word: &'static str,
        mut added: Vec<UndoStep>,
        cx: &mut Context<Self>,
    ) {
        let expiry = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_TIME).await;
            let _ = this.update(cx, |this, cx| {
                this.undo = None;
                cx.notify();
            });
        });
        // Changes of one kind made together are taken back together.
        let mut steps = match self.undo.take() {
            Some(undo) if undo.word == word => undo.steps,
            _ => Vec::new(),
        };
        steps.append(&mut added);
        self.undo = Some(Undo {
            word,
            steps,
            _expiry: expiry,
        });
        cx.notify();
    }

    pub(super) fn take_back(&mut self, window: AnyWindowHandle, cx: &mut Context<Self>) {
        let Some(undo) = self.undo.take() else {
            return;
        };
        let mut refused = Vec::new();
        for step in undo.steps {
            match step {
                UndoStep::Thread { id, op } => self.send(&id, op, window, cx),
                UndoStep::Draft(discarded) => {
                    if !crate::screens::thread::composer::state::can_restore_discarded(
                        &discarded, window, cx,
                    ) {
                        refused.push(UndoStep::Draft(discarded));
                        continue;
                    }
                    let sidebar = cx.entity();
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, cx| {
                            let _ = crate::screens::thread::composer::state::apply_discarded(
                                discarded, window, cx,
                            );
                        });
                        let _ = sidebar.update(cx, |_, cx| cx.notify());
                    });
                }
            }
        }
        if !refused.is_empty() {
            self.offer_undo_steps(undo.word, refused, cx);
        }
        cx.notify();
    }

    pub(super) fn start_rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self.thread(id).and_then(|thread| thread.str("title")) else {
            return;
        };
        if !self.can_operate(cx) {
            return;
        }
        let title = title.to_owned();
        let input = input_state(window, cx, strings::THREAD_TITLE);
        input.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
        });
        let done = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.finish_rename(window, cx),
            InputEvent::Change | InputEvent::Focus => {}
        });
        self.rename = Some(Rename {
            thread_id: id.to_owned(),
            input,
            _input: done,
        });
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename.take() else {
            return;
        };
        let title = rename.input.read(cx).value().trim().to_owned();
        let held = self
            .thread(&rename.thread_id)
            .and_then(|thread| thread.str("title"));
        if !title.is_empty() && held != Some(title.as_str()) {
            let handle = window.window_handle();
            self.send(&rename.thread_id, Op::Rename { title }, handle, cx);
        }
        cx.notify();
    }

    fn group_threads(&self, group_id: &str) -> Vec<String> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        snapshot
            .threads
            .iter()
            .filter(|thread| thread.str("deletedAt").is_none())
            .filter(|thread| {
                thread.get("group").and_then(|group| field(group, "id")) == Some(group_id)
            })
            .map(|thread| thread.id().to_owned())
            .collect()
    }

    fn start_new_group(
        &mut self,
        targets: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if targets.is_empty() || self.rename_group.is_some() {
            return;
        }
        let id = crate::live::commands::new_id();
        let name = strings::DEFAULT_GROUP_NAME.to_owned();
        let handle = window.window_handle();
        for thread_id in &targets {
            self.send(
                thread_id,
                Op::SetGroup {
                    id: id.clone(),
                    name: name.clone(),
                },
                handle,
                cx,
            );
        }
        self.start_rename_group(&id, &name, targets, window, cx);
    }

    pub(super) fn start_rename_group(
        &mut self,
        id: &str,
        name: &str,
        thread_ids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if thread_ids.is_empty() || self.rename_group.is_some() {
            return;
        }
        let input = input_state(window, cx, strings::GROUP_NAME);
        input.update(cx, |input, cx| {
            input.set_value(name.to_owned(), window, cx);
            input.focus(window, cx);
        });
        let done = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } | InputEvent::Blur => {
                this.finish_rename_group(window, cx)
            }
            InputEvent::Change | InputEvent::Focus => {}
        });
        self.rename_group = Some(RenameGroup {
            id: id.to_owned(),
            thread_ids,
            input,
            _input: done,
        });
        cx.notify();
    }

    pub(super) fn finish_rename_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename_group.take() else {
            return;
        };
        let name = rename.input.read(cx).value().trim().to_owned();
        let held = self
            .thread(&rename.thread_ids[0])
            .and_then(|thread| thread.get("group"))
            .and_then(|group| field(group, "name"));
        if !name.is_empty() && held != Some(name.as_str()) {
            let handle = window.window_handle();
            for thread_id in &rename.thread_ids {
                self.send(
                    thread_id,
                    Op::SetGroup {
                        id: rename.id.clone(),
                        name: name.clone(),
                    },
                    handle,
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn ask_delete(&mut self, ids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.preference("confirmThreadDelete", true) {
            self.delete(&ids, window, cx);
            return;
        }
        let question = match ids.as_slice() {
            [id] => {
                let title = self.thread(id).and_then(|thread| thread.str("title"));
                Question {
                    title: strings::ASK_DELETE
                        .replace("{title}", title.unwrap_or_default())
                        .into(),
                    description: strings::ASK_DELETE_DETAIL.into(),
                    confirm: strings::DELETE.into(),
                    destructive: true,
                }
            }
            _ => Question {
                title: strings::ASK_DELETE_MANY
                    .replace("{count}", &ids.len().to_string())
                    .into(),
                description: strings::ASK_DELETE_MANY_DETAIL.into(),
                confirm: strings::DELETE.into(),
                destructive: true,
            },
        };
        let view = cx.weak_entity();
        ask(window, cx, question, move |window, cx| {
            let _ = view.update(cx, |this, cx| this.delete(&ids, window, cx));
        });
    }

    fn delete(&mut self, ids: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let deleted: HashSet<String> = ids.iter().cloned().collect();
        for id in ids {
            match self.removable_worktree(id, &deleted, cx) {
                Some(worktree) => self.check_worktree(id, worktree, &deleted, window, cx),
                None => self.stop_and_delete(id, None, window.window_handle(), cx),
            }
        }
    }

    /// The worktree to ask about when `id` goes; `None` when the server's cleanup decides.
    fn removable_worktree(
        &self,
        id: &str,
        deleted: &HashSet<String>,
        cx: &App,
    ) -> Option<Worktree> {
        let threads = &self.snapshot()?.threads;
        let path = orphaned_worktree(threads, id, deleted)?;
        let project_id = self.thread(id)?.str("projectId")?;
        let project = self.project(project_id)?;
        let settings = self.config_of(id)?.get("settings")?.as_object()?;
        let automatic = resolve_worktree_cleanup(settings, Some(project_id)).worktree_on_delete;
        if self.is_scratch(project) || automatic || !holds(cx, SOURCE_CONTROL_WRITE) {
            return None;
        }
        Some(Worktree {
            path: path.to_owned(),
            project_root: project.str("workspaceRoot")?.to_owned(),
        })
    }

    /// The rows here may leave out idle subagents, so the server says whether Ortres manages the
    /// worktree and who else uses it.
    fn check_worktree(
        &mut self,
        id: &str,
        worktree: Worktree,
        deleted: &HashSet<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut going = deleted.clone();
        if let Some(snapshot) = self.snapshot() {
            let side_chats = snapshot.threads.iter().filter(|it| is_side_chat_of(it, id));
            going.extend(side_chats.map(|it| it.id().to_owned()));
        }
        let (id, handle) = (id.to_owned(), window.window_handle());
        let request = json!({ "worktreePath": worktree.path });
        call_in(
            cx,
            Some(self.environment_of(&id)),
            "orchestration.getWorktreeThreadIds",
            request,
            move |this, answer, cx| {
                let free = answer.is_ok_and(|answer| may_remove_worktree(&answer, &id, &going));
                if !free {
                    this.stop_and_delete(&id, None, handle, cx);
                    return;
                }
                let view = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        view.update(cx, |this, cx| this.ask_worktree(&id, worktree, window, cx))
                    });
                });
            },
        );
    }

    fn ask_worktree(
        &mut self,
        id: &str,
        worktree: Worktree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = worktree_name(&worktree.path);
        let question = Question {
            title: strings::ASK_WORKTREE.into(),
            description: format!("{name}\n{}", strings::ASK_WORKTREE_DETAIL).into(),
            confirm: strings::DELETE.into(),
            destructive: true,
        };
        let answer = |worktree: Option<Worktree>| {
            let (view, id) = (cx.weak_entity(), id.to_owned());
            move |window: &mut Window, cx: &mut App| {
                let handle = window.window_handle();
                let _ = view.update(cx, |this, cx| {
                    this.stop_and_delete(&id, worktree.clone(), handle, cx);
                });
            }
        };
        let (yes, no) = (answer(Some(worktree)), answer(None));
        ask_either(window, cx, question, yes, no);
    }

    /// Lets go of the running agent first, as `stopThreadSession` does; a failure there does not
    /// keep the thread.
    fn stop_and_delete(
        &mut self,
        id: &str,
        worktree: Option<Worktree>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let running = self
            .thread(id)
            .and_then(|thread| thread.get("runtime"))
            .is_some_and(|runtime| !runtime.is_null());
        let id = id.to_owned();
        if !running {
            self.delete_now(id, worktree, window, cx);
            return;
        }
        let owner = Some(self.environment_of(&id));
        detach_sessions_in(cx, owner, id.clone(), move |this, cx| {
            this.delete_now(id, worktree, window, cx);
        });
    }

    /// `getFallbackThreadIdAfterDelete`: the thread to show in the place of `id`.
    fn fallback(&self, id: &str) -> Option<String> {
        let snapshot = self.snapshot()?;
        let project = self.thread(id)?.str("projectId")?;
        let requests = model::subagent_requests(&snapshot.threads);
        let rows: Vec<_> = snapshot
            .threads
            .iter()
            .filter(|thread| {
                let request = requests.get(thread.id()).copied();
                thread.id() != id
                    && thread.str("projectId") == Some(project)
                    && model::is_listed(thread)
                    && thread.str("settledOverride") != Some("settled")
                    && model::snoozed_until(thread, request, self.now_ms).is_none()
            })
            .map(|thread| (thread.id(), model::sort_input(thread)))
            .collect();
        sort_threads(&rows, |(_, input)| input, SidebarThreadSortOrder::UpdatedAt)
            .first()
            .map(|(id, _)| (*id).to_owned())
    }

    fn delete_now(
        &mut self,
        id: String,
        worktree: Option<Worktree>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let next = self.fallback(&id);
        let environment = self.environment_of(&id);
        let owner = Some(environment.clone());
        dispatch_in(
            cx,
            owner,
            Op::Delete.payload(&id),
            move |this, answer, cx| {
                if let Err(error) = answer {
                    notify_failure(window, strings::FAILED_DELETE, &error, cx);
                    return;
                }
                if this.open_thread.as_deref() == Some(id.as_str()) {
                    match next {
                        Some(next) => this.open(&next, cx),
                        None => navigate("/", cx),
                    }
                }
                if let Some(worktree) = worktree {
                    this.remove_worktree(environment, worktree, false, window, cx);
                }
            },
        );
    }

    fn remove_worktree(
        &mut self,
        environment: String,
        worktree: Worktree,
        force: bool,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let request = json!({
            "cwd": worktree.project_root,
            "path": worktree.path,
            "force": force,
        });
        let owner = Some(environment.clone());
        call_in(
            cx,
            owner,
            "vcs.removeWorktree",
            request,
            move |_, answer, cx| {
                let Err(error) = answer else {
                    return;
                };
                let message = reason(&error);
                if force || !has_local_changes(&message) {
                    failed_worktree(&worktree, &error, window, cx);
                    return;
                }
                let question = Question {
                    title: strings::ASK_DIRTY_WORKTREE.into(),
                    description: format!(
                        "{}\n{}",
                        worktree_name(&worktree.path),
                        strings::ASK_DIRTY_WORKTREE_DETAIL
                    )
                    .into(),
                    confirm: strings::DELETE.into(),
                    destructive: true,
                };
                let view = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        ask(window, cx, question, move |window, cx| {
                            let (worktree, handle) = (worktree.clone(), window.window_handle());
                            let environment = environment.clone();
                            let _ = view.update(cx, |this, cx| {
                                this.remove_worktree(environment, worktree, true, handle, cx);
                            });
                        });
                    });
                });
            },
        );
    }
}

fn failed_worktree(worktree: &Worktree, error: &DataError, window: AnyWindowHandle, cx: &mut App) {
    let message = strings::COULD_NOT_REMOVE
        .replace("{path}", worktree_name(&worktree.path))
        .replace("{message}", &reason(error));
    let note = Notification::error(message).title(strings::FAILED_DELETE_WORKTREE);
    notify(window, note, cx);
}
