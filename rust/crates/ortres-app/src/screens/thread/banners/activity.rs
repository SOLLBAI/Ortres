//! Two banners about what goes on beside the conversation: work that runs on in the background
//! (`backgroundWorkNowItem`) and a checkout that left the thread's branch
//! (`branchMismatchBannerItem`).

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use ortres_client::command_label::command_display_text;
use ortres_client::store::Row;
use ortres_client::thread_commands::StopTurn;
use ortres_shared::agent_awareness::background_work_holds_completion;
use serde_json::{Value, json};

use super::strings as copy;
use crate::data::{ORCHESTRATION_OPERATE, SOURCE_CONTROL_WRITE};
use crate::live::Live;
use crate::live::commands::holds;
use crate::screens::thread::composer::banner::{NoticeCard, Tone};
use crate::screens::thread::composer::draft::Notice;
use crate::screens::thread::composer::state::Composer;
use crate::screens::thread::composer::submit::capability;
use crate::screens::thread::git::checkout::Checkout;
use crate::screens::thread::requests::children::{Waiting, waiting};
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, InlineButton, InlineButtonTone};

/// How long "Stopping..." stands before the button can be pressed again.
const STOP_RETRY: Duration = Duration::from_secs(10);

/// `BACKGROUND_WORK_KINDS`, in the order they are listed: the kind and its plural.
const KINDS: [(&str, &str, &str); 4] = [
    ("subagent", "subagent", "subagents"),
    ("command", "command", "commands"),
    ("monitor", "monitor", "monitors"),
    ("background_task", "background task", "background tasks"),
];

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Work {
    pub title: String,
    /// What runs, when there is more than the title says.
    pub detail: Option<String>,
    pub only_commands: bool,
    /// The thread of the one subagent that runs.
    pub child: Option<String>,
}

fn kind_of(task: &Value) -> usize {
    let kind = task["kind"].as_str().unwrap_or_default();
    KINDS
        .iter()
        .position(|(name, ..)| *name == kind)
        .unwrap_or(KINDS.len() - 1)
}

/// The words for the kind of a task, also for one the app does not know yet.
pub(super) fn kind_label(task: &Value) -> String {
    let kind = task["kind"].as_str().unwrap_or_default();
    let known = KINDS.iter().find(|(name, ..)| *name == kind);
    known.map_or_else(|| kind.replace('_', " "), |held| held.1.to_owned())
}

/// `presentPendingBackgroundWork`
pub(super) fn present(tasks: &[Value]) -> Option<Work> {
    let mut items: Vec<(usize, Option<String>, &Value)> = tasks
        .iter()
        .map(|task| {
            let kind = kind_of(task);
            let description = task["description"].as_str().map(str::trim);
            let label =
                description
                    .filter(|words| !words.is_empty())
                    .map(|words| match KINDS[kind].0 {
                        "command" | "monitor" => command_display_text(words),
                        _ => words.to_owned(),
                    });
            (kind, label, task)
        })
        .collect();
    items.sort_by_key(|(kind, ..)| *kind);
    let waiting = background_work_holds_completion(tasks);
    let verb = if waiting { "Waiting" } else { "Running" };
    let only_commands = items.iter().all(|(kind, ..)| *kind != 0);
    if let [(kind, label, task)] = items.as_slice() {
        let title = match label {
            Some(label) => format!("{verb} · {label}"),
            None => {
                let on = if waiting { " on" } else { "" };
                format!("{verb}{on} a {}", KINDS[*kind].1)
            }
        };
        let child = task["childThreadId"].as_str().filter(|_| *kind == 0);
        return Some(Work {
            title,
            detail: None,
            only_commands,
            child: child.map(str::to_owned),
        });
    }
    let groups: Vec<String> = KINDS
        .iter()
        .enumerate()
        .filter_map(|(at, (_, one, many))| {
            let count = items.iter().filter(|(kind, ..)| *kind == at).count();
            let noun = if count == 1 { one } else { many };
            (count > 0).then(|| format!("{count} {noun}"))
        })
        .collect();
    let (last, first) = groups.split_last()?;
    let groups = match first {
        [] => last.clone(),
        [one] => format!("{one} and {last}"),
        _ => format!("{}, and {last}", first.join(", ")),
    };
    let on = if waiting { " on" } else { "" };
    let names: Vec<String> = items
        .iter()
        .map(|(kind, label, _)| label.clone().unwrap_or_else(|| KINDS[*kind].1.to_owned()))
        .collect();
    Some(Work {
        title: format!("{verb}{on} {groups}"),
        detail: Some(names.join(", ")),
        only_commands,
        child: None,
    })
}

/// `childThreadInputsTitle`
fn child_title(children: &[Waiting<'_>]) -> String {
    let count = children.len();
    let approvals = children.iter().filter(|child| child.approval).count();
    let need = match approvals {
        0 => "input",
        all if all == count => "approval",
        _ => "you",
    };
    let side_chats = children.iter().filter(|child| child.side_chat).count();
    if count == 1 {
        let kind = if side_chats == 1 {
            "Side chat"
        } else {
            "Subagent"
        };
        return format!("{kind} needs {need}");
    }
    let kind = match side_chats {
        0 => "subagents",
        all if all == count => "side chats",
        _ => "threads",
    };
    format!("{count} {kind} need {need}")
}

/// The branch the thread last ran on and the one that is checked out now, when they differ and
/// the thread works in the project's own folder.
pub(super) fn mismatch(thread: &Row, current: Option<&str>) -> Option<(String, String)> {
    if thread.str("worktreePath").is_some() {
        return None;
    }
    let branch = thread.str("branch").filter(|branch| !branch.is_empty())?;
    let current = current.filter(|current| !current.is_empty() && *current != branch)?;
    Some((branch.to_owned(), current.to_owned()))
}

impl Composer {
    /// Follows the checkout of the project's folder, for the branch banner.
    pub(super) fn follow_checkout(&mut self, cx: &mut Context<Self>) {
        let thread = self.thread_shell();
        let wanted = thread.filter(|thread| {
            thread.str("worktreePath").is_none() && thread.str("branch").is_some()
        });
        let cwd = wanted
            .and(self.project.as_ref())
            .and_then(|project| project.str("workspaceRoot"));
        let held = self.banners.checkout.as_ref();
        if held.map(|(checkout, _)| checkout.read(cx).cwd()) == cwd {
            return;
        }
        let cwd = cwd.map(str::to_owned);
        self.banners.checkout = cwd.map(|cwd| {
            let checkout = Checkout::of(&cwd, cx);
            let subscription = cx.observe(&checkout, |_, _, cx| cx.notify());
            (checkout, subscription)
        });
    }

    /// Subagents and side chats that wait on the user, unless this thread itself does
    /// (`childInputNowItem`).
    pub(super) fn child_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let shell = self.thread_shell()?;
        let own = shell.get("pendingRuntimeRequest");
        if own.is_some_and(|request| !request.is_null()) {
            return None;
        }
        let snapshot = self.shell.as_ref()?.snapshot.as_ref()?;
        let children = waiting(&snapshot.threads, self.environment_id(), self.thread_id()?);
        let first = children.first()?;
        let child = first.id.to_owned();
        let label = if first.approval {
            copy::OPEN_APPROVAL
        } else {
            copy::OPEN_QUESTION
        };
        let open = InlineButton::new("child-open", label)
            .on_click(cx.listener(move |this, _, _, cx| this.open_child(&child, cx)));
        // With several, each title is a link of its own.
        let mut actions = Vec::new();
        if children.len() > 1 {
            for (index, child) in children.iter().enumerate() {
                let id = child.id.to_owned();
                let link = InlineButton::new(format!("child-link-{index}"), child.title.to_owned())
                    .tone(InlineButtonTone::Muted)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_child(&id, cx)));
                actions.push(link.into_any_element());
            }
        }
        actions.push(open.into_any_element());
        let title = (children.len() == 1).then(|| first.title.to_owned());
        Some(NoticeCard {
            id: "child-input",
            icon: if first.approval {
                IconName::ShieldQuestionMark
            } else {
                IconName::MessageCircle
            },
            tone: Tone::Neutral,
            title: child_title(&children).into(),
            description: title.map(Into::into),
            actions,
        })
    }

    pub(super) fn open_child(&self, child: &str, cx: &mut Context<Self>) {
        let context = self.context();
        let own = context.as_ref().map(|context| context.read(cx));
        let environment = own.and_then(|context| context.environment_id());
        let environment = environment.map(str::to_owned);
        let active = || Live::get(cx)?.data()?.active_id();
        if let Some(environment) = environment.or_else(active) {
            crate::shell::navigate(format!("/{environment}/{child}"), cx);
        }
    }

    pub(super) fn background_row(&self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let thread = self.thread_shell()?;
        let tasks = thread.get("pendingBackgroundTasks")?.as_array()?;
        let work = present(tasks)?;
        let mut actions = Vec::new();
        if let Some(child) = work.child {
            let open = InlineButton::new("background-open", copy::OPEN_THREAD)
                .on_click(cx.listener(move |this, _, _, cx| this.open_child(&child, cx)));
            actions.push(open.into_any_element());
        }
        let details = InlineButton::new("background-details", copy::DETAILS).on_click(cx.listener(
            |_, _, window, cx| {
                let composer = cx.entity();
                Self::open_work_details(window, composer, cx);
            },
        ));
        actions.push(details.into_any_element());
        let is_stopping = self.banners.stopping_background.is_some();
        // Interrupt stops the active run first, not this work; the composer has that button.
        let can_stop = !self.info.running && !is_stopping && holds(cx, ORCHESTRATION_OPERATE);
        let label = if is_stopping {
            copy::STOPPING_WORK
        } else {
            copy::STOP_WORK
        };
        let stop = InlineButton::new("background-stop", label)
            .disabled(!can_stop)
            .on_click(cx.listener(|this, _, window, cx| this.stop_background(window, cx)));
        actions.push(stop.into_any_element());
        Some(NoticeCard {
            id: "background-work",
            icon: if work.only_commands {
                IconName::Terminal
            } else {
                IconName::CircleDashed
            },
            tone: Tone::Neutral,
            title: work.title.into(),
            description: work.detail.map(Into::into),
            actions,
        })
    }

    fn stop_background(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(thread_id) = self.thread_id().map(str::to_owned) else {
            return;
        };
        let config = self.config(cx);
        let stop = if capability(config.as_deref(), "threadStop") == Some(&Value::Bool(true)) {
            StopTurn::Thread
        } else {
            let runs = self
                .seen
                .as_ref()
                .and_then(|state| state.projection.as_ref());
            let Some(run) = runs.and_then(|shown| shown.runs.last()) else {
                return;
            };
            StopTurn::Run(run.id().to_owned())
        };
        self.banners.stopping_background = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STOP_RETRY).await;
            let _ = this.update(cx, |this, cx| {
                this.banners.stopping_background = None;
                cx.notify();
            });
        }));
        cx.notify();
        self.ask(
            cx,
            |data| async move { Ok(data.thread_commands()?.stop_turn(&thread_id, stop).await?) },
            |this, result, window, cx| {
                if let Err(error) = result {
                    this.banners.stopping_background = None;
                    let notice = Notice::error(copy::STOP_WORK_FAILED).detail(error.to_string());
                    this.report(notice, window, cx);
                }
            },
        );
    }

    /// Shown once something is written, and kept until the branches agree or it is dismissed.
    pub(super) fn branch_row(&mut self, cx: &mut Context<Self>) -> Option<NoticeCard> {
        let thread = self.thread_shell()?;
        let checkout = &self.banners.checkout.as_ref()?.0;
        let current = checkout.read(cx).local()?.ref_name.clone();
        let cwd = checkout.read(cx).cwd().to_owned();
        let (branch, current) = mismatch(&thread, current.as_deref())?;
        let key = format!("{}:{branch}:{current}", thread.id());
        let dismissal = format!("branch:{key}");
        if self.is_dismissed(&dismissal, cx) {
            return None;
        }
        let written = self.active_draft().is_some_and(|draft| {
            !draft.text(cx).trim().is_empty() || !draft.attachments.is_empty()
        });
        if written {
            self.banners.mismatch_shown = Some(key);
        } else if self.banners.mismatch_shown.as_ref() != Some(&key) {
            return None;
        }
        let restoring = self.banners.restoring;
        let target = (cwd, branch.clone());
        let restore = Button::new("branch-restore")
            .label(if restoring {
                copy::RESTORING
            } else {
                copy::RESTORE_BRANCH
            })
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Xs)
            .disabled(restoring || !holds(cx, SOURCE_CONTROL_WRITE))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.restore_branch(&target.0, &target.1, window, cx);
            }));
        let dismiss = IconButton::new("branch-dismiss", IconName::X)
            .label(copy::DISMISS_BRANCH)
            .tooltip(copy::DISMISS_BRANCH)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.dismiss_banner(dismissal.clone(), cx);
            }));
        Some(NoticeCard {
            id: "branch-mismatch",
            icon: IconName::GitBranch,
            tone: Tone::Neutral,
            title: copy::branch_changed(&branch).into(),
            description: Some(copy::branch_detail(&branch, &current).into()),
            actions: vec![restore.into_any_element(), dismiss.into_any_element()],
        })
    }

    fn restore_branch(&mut self, cwd: &str, branch: &str, _: &mut Window, cx: &mut Context<Self>) {
        let payload = json!({ "cwd": cwd, "refName": branch });
        self.banners.restoring = true;
        cx.notify();
        self.ask(
            cx,
            |data| async move { Ok(data.call(None, "vcs.switchRef", payload).await?) },
            |this, result, window, cx| {
                this.banners.restoring = false;
                if let Err(error) = result {
                    let notice = Notice::error(copy::SWITCH_FAILED).detail(error.to_string());
                    this.report(notice, window, cx);
                }
                cx.notify();
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn says_what_runs_and_whether_the_turn_waits_for_it() {
        let one = present(&[json!({"taskId": "1", "kind": "command", "description": "ls"})]);
        assert_eq!(one.map(|work| work.title).as_deref(), Some("Running · ls"));
        let many = present(&[
            json!({"taskId": "1", "kind": "command", "description": "ls"}),
            json!({"taskId": "2", "kind": "subagent"}),
            json!({"taskId": "3", "kind": "command"}),
        ])
        .unwrap();
        assert_eq!(many.title, "Waiting on 1 subagent and 2 commands");
        assert_eq!(many.detail.as_deref(), Some("subagent, ls, command"));
        assert_eq!(present(&[]), None);
    }

    #[test]
    fn only_the_projects_own_folder_can_leave_the_branch() {
        let thread = |value: Value| Row::from(value);
        let local = thread(json!({"branch": "main"}));
        assert_eq!(
            mismatch(&local, Some("work")),
            Some(("main".to_owned(), "work".to_owned()))
        );
        assert_eq!(mismatch(&local, Some("main")), None);
        let worktree = thread(json!({"branch": "main", "worktreePath": "/w"}));
        assert_eq!(mismatch(&worktree, Some("work")), None);
    }
}
