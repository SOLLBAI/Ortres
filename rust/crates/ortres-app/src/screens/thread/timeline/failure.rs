//! The row of a turn that failed: what happened, and what can be done about it
//! (the `error` item of `TimelineWorkEntryRow.tsx` and `MissingFolderActions.tsx`).

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use ortres_client::store::{Row, ThreadState};
use ortres_client::thread_commands::uuid_v4;
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};

use super::draw::id;
use super::rows::TimelineRow;
use super::strings;
use super::view::{DISPATCH, TimelineView};
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::{self, Live};
use crate::screens::thread::panel::details::usage_rules::upcoming;
use crate::ui::{Button, ButtonSize, ButtonVariant};

/// `ORCHESTRATION_V2_WORKSPACE_PREPARATION_FAILURE_CODE`
const WORKSPACE_PREPARATION_FAILURE_CODE: &str = "workspace_preparation_failed";
/// `ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE`
const WORKSPACE_MISSING: &str = "workspace_missing";

/// What the buttons of failed turns have under way.
#[derive(Default)]
pub struct Recoveries {
    /// Runs whose preparation is being retried.
    retrying: HashSet<String>,
    saving: bool,
    /// The folder the project was pointed at.
    folder: Option<String>,
}

/// The project whose folder is gone.
#[derive(Clone)]
struct Project {
    id: String,
    root: String,
}

/// Whether the run's workspace can be prepared again.
fn can_retry(state: &ThreadState, run: &str) -> bool {
    let runs = state.projection.iter().flat_map(|shown| shown.runs.iter());
    runs.into_iter().any(|held| {
        held.id() == run
            && held.str("status") == Some("failed")
            && held
                .get("workspacePreparation")
                .is_some_and(|it| !it.is_null())
    })
}

impl TimelineView {
    pub(super) fn failure(&self, row: &TimelineRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        let item = &row.item;
        let failure = item.get("failure").cloned().unwrap_or_default();
        let is_limit = failure["class"] == "usage_limit";
        let tint = if is_limit {
            colors.warning_foreground
        } else {
            colors.destructive
        };
        let label = if is_limit {
            let reset = failure["resetAt"].as_str().and_then(date_parse);
            strings::usage_limit(
                reset
                    .map(|at| upcoming(at, self.now(), self.clock.is_twelve_hour()))
                    .as_deref(),
            )
        } else {
            match &row.kind {
                super::rows::RowKind::Line(line) => line.label.clone(),
                _ => String::new(),
            }
        };
        let time = item
            .str("startedAt")
            .or_else(|| item.str("updatedAt"))
            .and_then(date_parse)
            .map(|at| self.time(row, at, "failed-at"));
        let head = div()
            .flex()
            .items_start()
            .gap_2()
            .child(
                Icon::new(IconName::CircleAlert)
                    .size_4()
                    .flex_shrink_0()
                    .text_color(tint),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(tint)
                    .child(label),
            )
            .children(time);
        let message = failure["message"].as_str().filter(|_| !is_limit);
        let message = message.map(|message| {
            div()
                .ml_7()
                .py_1()
                .text_sm()
                .text_color(colors.foreground.opacity(0.8))
                .child(message.to_owned())
        });
        let is_missing = failure["code"] == WORKSPACE_MISSING;
        let folder = is_missing.then(|| self.folder_actions(row, cx)).flatten();
        let run = item
            .str("runId")
            .filter(|run| {
                failure["code"] == WORKSPACE_PREPARATION_FAILURE_CODE && can_retry(&self.shown, run)
            })
            .map(str::to_owned);
        let retry = run.map(|run| {
            let button = Button::new(id(&row.key, "retry"))
                .label(strings::RETRY)
                .icon(IconName::RotateCcw)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(self.recoveries.retrying.contains(&run))
                .on_click(cx.listener(move |this, _, _, cx| this.retry(run.clone(), cx)));
            div().ml_7().pb_1().flex().child(button)
        });
        div()
            .px_1()
            .pb_2()
            .min_w_0()
            .child(head)
            .children(message)
            .children(folder)
            .children(retry)
            .into_any_element()
    }

    /// `missingFolderProject`: a thread in a worktree runs elsewhere, and the server makes a
    /// missing worktree again itself.
    fn folder_actions(&self, row: &TimelineRow, cx: &mut Context<Self>) -> Option<Div> {
        if let Some(folder) = &self.recoveries.folder {
            let words = div()
                .ml_7()
                .pb_1()
                .text_sm()
                .text_color(self.theme.colors.muted_foreground)
                .child(strings::project_uses(folder));
            return Some(words);
        }
        let thread = &self.shown.projection.as_ref()?.thread;
        if thread.str("worktreePath").is_some() {
            return None;
        }
        let shell = Live::get(cx)?.shell()?;
        let mut projects = shell.snapshot.as_ref()?.projects.iter();
        let held: &Row = projects.find(|held| Some(held.id()) == thread.str("projectId"))?;
        let project = Project {
            id: held.id().to_owned(),
            root: held.str("workspaceRoot")?.to_owned(),
        };
        // Only a server on this computer can be shown a folder of this computer.
        let data = Live::get(cx).and_then(Live::data);
        let is_local = data
            .and_then(|data| data.environment(None).ok())
            .is_some_and(|environment| environment.id() == LOCAL_ENVIRONMENT);
        let choose = is_local.then(|| {
            let project = project.clone();
            Button::new(id(&row.key, "choose-folder"))
                .label(strings::CHOOSE_FOLDER)
                .icon(IconName::FolderOpen)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(self.recoveries.saving)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choose_folder(project.clone(), cx);
                }))
        });
        let create = Button::new(id(&row.key, "create-folder"))
            .label(strings::CREATE_FOLDER)
            .icon(IconName::FolderPlus)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .disabled(self.recoveries.saving)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.save_folder(&project.id, project.root.clone(), true, cx);
            }));
        let buttons = div()
            .ml_7()
            .pb_1()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(choose)
            .child(create);
        Some(buttons)
    }

    fn choose_folder(&mut self, project: Project, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.first().and_then(|path| path.to_str()) else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.save_folder(&project.id, path.to_owned(), false, cx);
            });
        })
        .detach();
    }

    fn save_folder(&mut self, project: &str, root: String, create: bool, cx: &mut Context<Self>) {
        let Ok(command) = uuid_v4() else {
            return;
        };
        let mut payload = json!({
            "type": "project.update",
            "commandId": command,
            "projectId": project,
            "workspaceRoot": root,
        });
        if create {
            payload["createWorkspaceRootIfMissing"] = Value::Bool(true);
        }
        self.recoveries.saving = true;
        self.problem = None;
        cx.notify();
        live::call(cx, "projects.mutate", payload, move |this, result, cx| {
            this.recoveries.saving = false;
            match result {
                Ok(_) => this.recoveries.folder = Some(root),
                Err(error) => {
                    this.problem = Some(format!("{} {error}", strings::FOLDER_FAILED));
                }
            }
            cx.notify();
        });
    }

    fn retry(&mut self, run: String, cx: &mut Context<Self>) {
        let thread = self.shown.projection.as_ref().map(|shown| &shown.thread);
        let (Some(thread), Ok(command)) = (thread, uuid_v4()) else {
            return;
        };
        let payload = json!({
            "type": "prepared-run.retry",
            "commandId": command,
            "threadId": thread.id(),
            "runId": run,
        });
        if !self.recoveries.retrying.insert(run.clone()) {
            return;
        }
        self.problem = None;
        cx.notify();
        live::call(cx, DISPATCH, payload, move |this, result, cx| {
            this.recoveries.retrying.remove(&run);
            if let Err(error) = result {
                this.problem = Some(error.to_string());
            }
            cx.notify();
        });
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::super::recorded;
    use super::*;

    #[test]
    fn only_a_failed_preparation_is_retried() {
        let state = recorded::state(&json!({"thread": {"id": "thread-1"}, "runs": [
            {"id": "a", "status": "failed", "workspacePreparation": {}},
            {"id": "b", "status": "failed"},
            {"id": "c", "status": "running", "workspacePreparation": {}},
        ]}));
        assert!(can_retry(&state, "a"));
        assert!(!can_retry(&state, "b") && !can_retry(&state, "c"));
    }
}
