//! The Scheduled tasks page, built from the shared settings controls.

use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::{Draft, Filter, copy};
use crate::data::{DataError, ORCHESTRATION_OPERATE};
use crate::live::commands::{Question, ask, now_ms, reason, twelve_hour};
use crate::live::{self, Live};
use crate::screens::settings::connected::{
    Form, Notice, ServerState, TextField, flag, holds_scope, list, ready_config, text,
};
use crate::screens::settings::fields::Page;
use crate::screens::settings::model_choice::ModelChoice;
use crate::screens::worktrees::base_branch::{BaseBranchEvent, BaseBranchPicker};
use crate::theme::Theme;
use crate::ui::{
    ActionMenu, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog, InputField,
    InputSize, Select, SelectOption, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, Switch, TextareaField,
};

const DAYS: [(u64, &str); 7] = [
    (1, "Mo"),
    (2, "Tu"),
    (3, "We"),
    (4, "Th"),
    (5, "Fr"),
    (6, "Sa"),
    (0, "Su"),
];

/// The open dialog.
enum Open {
    Editor {
        draft: Box<Draft>,
        /// Rows are keyed by it, so that a removed filter does not leave its text to the next.
        removed: usize,
        base: Option<(Entity<BaseBranchPicker>, Subscription)>,
    },
    Deliveries {
        task: Value,
        deliveries: Option<Vec<Value>>,
        selected: Option<Value>,
        /// A delivery was asked for and has not arrived.
        waiting: bool,
        error: Option<String>,
    },
}

pub struct ScheduledTasksScreen {
    /// The data of the pictures; the running app reads the server.
    recorded: Option<Value>,
    tasks: Option<Vec<Value>>,
    failed: Option<String>,
    stream: live::Following,
    /// `None` shows the tasks of every project.
    project: Option<String>,
    open: Option<Open>,
    form: Form,
    notice: Option<Notice>,
    saving: bool,
    copied: bool,
    prompt: Option<Entity<TextareaState>>,
    _live: Subscription,
}

impl Page for ScheduledTasksScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }

    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

fn run_status(status: &str) -> Option<(&'static str, BadgeVariant)> {
    match status {
        "running" => Some((copy::RUNNING, BadgeVariant::Info)),
        "succeeded" => Some((copy::SUCCEEDED, BadgeVariant::Success)),
        "failed" => Some((copy::FAILED, BadgeVariant::Error)),
        _ => None,
    }
}

impl ScheduledTasksScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut screen = Self {
            recorded: None,
            tasks: None,
            failed: None,
            stream: live::Following::default(),
            project: None,
            open: None,
            form: Form::default(),
            notice: None,
            saving: false,
            copied: false,
            prompt: None,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.follow(cx);
                cx.notify();
            }),
        };
        screen.follow(cx);
        screen
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let mut screen = Self::new(cx);
        screen.tasks = Some(list(&recorded, "tasks").to_vec());
        screen.recorded = Some(recorded);
        screen
    }

    /// The dialog on the recorded webhook task, for its test.
    pub fn open_recorded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.tasks.as_ref().and_then(|tasks| tasks.last().cloned());
        self.edit(task.as_ref(), window, cx);
    }

    /// Follows the server's list while it is connected.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.recorded.is_some() || !self.stream.is_due(cx) || ready_config(cx).is_none() {
            return;
        }
        let stream = live::follow(
            cx,
            "scheduledTasks.subscribe",
            json!({}),
            |this: &mut Self, value, cx| {
                this.tasks = Some(list(&value, "tasks").to_vec());
                this.failed = None;
                cx.notify();
            },
            |this, error: Option<DataError>, cx| {
                this.stream.end();
                this.failed = error.map(|error| reason(&error));
                cx.notify();
            },
        );
        self.stream.start(stream, cx);
    }

    fn config(&self, cx: &App) -> Option<Arc<Value>> {
        match &self.recorded {
            Some(recorded) => Some(Arc::new(recorded["config"].clone())),
            None => ready_config(cx),
        }
    }

    fn projects(&self, cx: &App) -> Vec<Value> {
        if let Some(recorded) = &self.recorded {
            return list(recorded, "projects").to_vec();
        }
        let shell = Live::get(cx).and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        snapshot
            .map(|snapshot| {
                let rows = snapshot.projects.iter();
                rows.map(|row| row.value().clone()).collect()
            })
            .unwrap_or_default()
    }

    /// The threads of a project that a task can move to, the latest first.
    fn threads(project_id: &str, cx: &App) -> Vec<(String, String)> {
        let shell = Live::get(cx).and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let Some(snapshot) = snapshot else {
            return Vec::new();
        };
        let mut threads: Vec<_> = snapshot
            .threads
            .iter()
            .filter(|thread| thread.str("projectId") == Some(project_id))
            .filter(|thread| thread.str("archivedAt").is_none())
            .filter(|thread| {
                let lineage = thread.get("lineage");
                let relation = lineage.and_then(|it| it.get("relationshipToParent")?.as_str());
                !matches!(relation, Some("side_chat" | "subagent"))
            })
            .collect();
        threads.sort_by(|one, two| two.str("updatedAt").cmp(&one.str("updatedAt")));
        let named = |thread: &&ortres_client::store::Row| {
            let title = thread.str("title").unwrap_or_default();
            (thread.id().to_owned(), title.to_owned())
        };
        threads.iter().map(named).collect()
    }

    fn can_operate(&self, cx: &App) -> bool {
        self.recorded.is_some() || holds_scope(ORCHESTRATION_OPERATE, cx)
    }

    fn act(&mut self, method: &'static str, payload: Value, cx: &mut Context<Self>) {
        live::call(cx, method, payload, |this: &mut Self, answer, cx| {
            if let Err(error) = answer {
                this.notice = Some(Notice::error(copy::NOT_UPDATED, reason(&error)));
                cx.notify();
            }
        });
    }

    fn edit(&mut self, task: Option<&Value>, window: &mut Window, cx: &mut Context<Self>) {
        let draft = match task {
            Some(task) => Draft::of(task),
            None => {
                let projects = self.projects(cx);
                let open = |project: &&Value| text(project, "archivedAt").is_none();
                let project = projects
                    .iter()
                    .filter(open)
                    .find(|project| {
                        let chosen = self.project.is_some()
                            && text(project, "id") == self.project.as_deref();
                        chosen || (self.project.is_none() && text(project, "pinnedAt").is_some())
                    })
                    .or_else(|| projects.iter().find(open));
                let model = self
                    .config(cx)
                    .and_then(|config| {
                        let configured = project
                            .and_then(|project| {
                                let id = text(project, "id")?;
                                let held = &config["settings"]["projectSettingsOverrides"][id];
                                held.get("defaultModelSelection")
                                    .or_else(|| project.get("defaultModelSelection"))
                                    .filter(|it| it.is_object())
                                    .cloned()
                            })
                            .or_else(|| {
                                let inherited = &config["settings"]["defaultModelSelection"];
                                inherited.is_object().then(|| inherited.clone())
                            });
                        crate::screens::thread::composer::model::catalog::starting_selection(
                            &config,
                            configured.as_ref(),
                        )
                    })
                    .unwrap_or_default();
                let id = project.and_then(|project| text(project, "id"));
                Draft::new(id.unwrap_or_default().to_owned(), model)
            }
        };
        self.form.forget("task-");
        self.prompt = None;
        self.copied = false;
        self.saving = false;
        self.notice = None;
        self.open = Some(Open::Editor {
            draft: Box::new(draft),
            removed: 0,
            base: None,
        });
        self.refresh_base(window, cx);
        cx.notify();
    }

    /// The picker of the base branch belongs to the draft's project.
    fn refresh_base(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let projects = self.projects(cx);
        let recorded = self.recorded.is_some();
        let Some(Open::Editor { draft, base, .. }) = &mut self.open else {
            return;
        };
        let cwd = projects
            .iter()
            .find(|project| text(project, "id") == Some(&draft.project_id))
            .and_then(|project| text(project, "workspaceRoot"))
            .map(str::to_owned)
            .filter(|_| !recorded);
        let (branch, from_origin) = (draft.base_ref.clone(), draft.from_origin);
        let picker = cx.new(|cx| BaseBranchPicker::new(cwd.clone(), branch, from_origin, cx));
        let picked = cx.subscribe(&picker, |this: &mut Self, _, event, cx| {
            if let Some(Open::Editor { draft, .. }) = &mut this.open {
                match event {
                    BaseBranchEvent::Branch(branch) => draft.base_ref.clone_from(branch),
                    BaseBranchEvent::FromRemote(from) => draft.from_origin = *from,
                }
                cx.notify();
            }
        });
        *base = Some((picker, picked));
        // Without a branch of its own the task starts from the repository's default one.
        if let (Some(cwd), true) = (cwd, draft.base_ref.is_empty()) {
            let request = json!({ "cwd": cwd, "limit": 100 });
            live::call(
                cx,
                "vcs.listRefs",
                request,
                |this: &mut Self, answer, cx| {
                    let Ok(answer) = answer else {
                        return;
                    };
                    let refs = list(&answer, "refs");
                    let found = ["isDefault", "current"]
                        .iter()
                        .find_map(|key| refs.iter().find(|item| flag(item, key) == Some(true)))
                        .and_then(|item| text(item, "name"));
                    if let (Some(Open::Editor { draft, .. }), Some(name)) = (&mut this.open, found)
                        && draft.base_ref.is_empty()
                    {
                        draft.base_ref = name.to_owned();
                        let refreshed = draft.base_ref.clone();
                        this.reshow_base(refreshed, cx);
                    }
                },
            );
        }
    }

    fn reshow_base(&mut self, branch: String, cx: &mut Context<Self>) {
        let projects = self.projects(cx);
        let Some(Open::Editor { draft, base, .. }) = &mut self.open else {
            return;
        };
        let cwd = projects
            .iter()
            .find(|project| text(project, "id") == Some(&draft.project_id))
            .and_then(|project| text(project, "workspaceRoot"))
            .map(str::to_owned);
        let from_origin = draft.from_origin;
        let picker = cx.new(|cx| BaseBranchPicker::new(cwd, branch, from_origin, cx));
        let picked = cx.subscribe(&picker, |this: &mut Self, _, event, cx| {
            if let Some(Open::Editor { draft, .. }) = &mut this.open {
                match event {
                    BaseBranchEvent::Branch(branch) => draft.base_ref.clone_from(branch),
                    BaseBranchEvent::FromRemote(from) => draft.from_origin = *from,
                }
                cx.notify();
            }
        });
        *base = Some((picker, picked));
        cx.notify();
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Draft)) {
        if let Some(Open::Editor { draft, .. }) = &mut self.open {
            change(draft);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn require_signature(&mut self, cx: &mut Context<Self>) {
        self.change(cx, |draft| draft.signature_enabled = true);
    }

    /// Types into the open dialog's fields and reads them back as a save does.
    #[cfg(test)]
    pub(super) fn typed_draft(
        &mut self,
        typed: &[(&str, &str)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Draft> {
        for (key, value) in typed {
            if !self.form.has(key) {
                return None;
            }
            let field = TextField::new("", "");
            let state = self
                .form
                .draft(*key, field, window, cx, |_: &mut Self, _, _| {});
            let value = value.to_string();
            state.update(cx, |state, cx| state.set_value(value, window, cx));
        }
        self.collect(cx);
        match &self.open {
            Some(Open::Editor { draft, .. }) => Some((**draft).clone()),
            _ => None,
        }
    }

    /// Takes over the text of the fields.
    fn collect(&mut self, cx: &App) {
        let Some(Open::Editor { draft, removed, .. }) = &mut self.open else {
            return;
        };
        let form = &self.form;
        let read = |key: &str, into: &mut String| {
            if form.has(key) {
                *into = form.value(key, cx);
            }
        };
        read("task-title", &mut draft.title);
        if let Some(prompt) = &self.prompt {
            draft.prompt = prompt.read(cx).value().to_string();
        }
        read("task-minutes", &mut draft.minutes);
        read("task-time", &mut draft.time);
        read("task-run-at", &mut draft.run_at);
        read("task-checkout", &mut draft.checkout);
        read("task-max-age", &mut draft.max_age);
        read("task-replay-key", &mut draft.replay_key);
        read("task-coalesce-key", &mut draft.coalesce_key);
        read("task-coalesce-window", &mut draft.coalesce_window);
        read("task-signature-header", &mut draft.signature_header);
        read("task-signature-prefix", &mut draft.signature_prefix);
        read("task-signature-secret", &mut draft.signature_secret);
        for (index, filter) in draft.filters.iter_mut().enumerate() {
            read(&format!("task-path-{removed}-{index}"), &mut filter.path);
            read(&format!("task-value-{removed}-{index}"), &mut filter.value);
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving || !self.can_operate(cx) {
            return;
        }
        self.collect(cx);
        let Some(Open::Editor { draft, .. }) = &self.open else {
            return;
        };
        match draft.upsert() {
            Err((title, detail)) => self.notice = Some(Notice::error(title, detail)),
            Ok(input) => {
                self.saving = true;
                self.notice = None;
                live::call(
                    cx,
                    "scheduledTasks.upsert",
                    input,
                    |this: &mut Self, answer, cx| {
                        this.saving = false;
                        match answer {
                            Ok(_) => this.open = None,
                            Err(error) => {
                                let notice = Notice::error(copy::NOT_SAVED, reason(&error));
                                this.notice = Some(notice);
                            }
                        }
                        cx.notify();
                    },
                );
            }
        }
        cx.notify();
    }

    fn deliveries(&mut self, task: Value, cx: &mut Context<Self>) {
        let request = json!({ "id": task["id"], "acceptAnyOutcome": true });
        self.open = Some(Open::Deliveries {
            task,
            deliveries: None,
            selected: None,
            waiting: false,
            error: None,
        });
        live::call(
            cx,
            "scheduledTasks.listWebhookDeliveries",
            request,
            |this: &mut Self, answer, cx| {
                if let Some(Open::Deliveries {
                    deliveries, error, ..
                }) = &mut this.open
                {
                    match answer {
                        Ok(answer) => *deliveries = Some(list(&answer, "deliveries").to_vec()),
                        Err(failed) => *error = Some(reason(&failed)),
                    }
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn delivery(&mut self, id: Value, cx: &mut Context<Self>) {
        let Some(Open::Deliveries { task, waiting, .. }) = &mut self.open else {
            return;
        };
        *waiting = true;
        let request = json!({ "id": task["id"], "deliveryId": id, "acceptAnyOutcome": true });
        live::call(
            cx,
            "scheduledTasks.getWebhookDelivery",
            request,
            |this: &mut Self, answer, cx| {
                if let Some(Open::Deliveries {
                    selected,
                    waiting,
                    error,
                    ..
                }) = &mut this.open
                {
                    *waiting = false;
                    match answer {
                        Ok(answer) => *selected = Some(answer["delivery"].clone()),
                        Err(failed) => *error = Some(reason(&failed)),
                    }
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn row(&self, task: &Value, cx: &mut Context<Self>) -> SettingsRow {
        let id = text(task, "id").unwrap_or_default().to_owned();
        let title = text(task, "title").unwrap_or_default().to_owned();
        let disabled = !self.can_operate(cx);
        let preferences = Live::get(cx)
            .map(|live| live.preferences().values().clone())
            .unwrap_or_default();
        let status = super::status_line(task, now_ms(), twelve_hour(&preferences));
        let task_id = id.clone();
        let toggle = Switch::new(format!("task-switch-{id}"))
            .checked(flag(task, "enabled") == Some(true))
            .disabled(disabled)
            .aria_label(copy::ENABLE_TASK.replace("{title}", &title))
            .on_change(
                cx.listener(move |this, enabled: &bool, _: &mut Window, cx| {
                    let payload = json!({ "id": task_id, "enabled": enabled });
                    this.act("scheduledTasks.setEnabled", payload, cx);
                }),
            );
        let screen = cx.weak_entity();
        let (edit_screen, edited) = (screen.clone(), task.clone());
        let mut menu = ActionMenu::new(
            SharedString::from(format!("task-actions-{id}")),
            copy::ACTIONS_FOR.replace("{title}", &title),
        )
        .disabled(disabled)
        .item(copy::EDIT, move |window, cx| {
            let _ = edit_screen.update(cx, |this, cx| this.edit(Some(&edited), window, cx));
        });
        if text(&task["schedule"], "type") == Some("webhook") {
            let (screen, task) = (screen.clone(), task.clone());
            menu = menu.item(copy::DELIVERIES, move |_, cx| {
                let task = task.clone();
                let _ = screen.update(cx, |this, cx| this.deliveries(task, cx));
            });
        } else {
            let (screen, id) = (screen.clone(), id.clone());
            menu = menu.item(copy::RUN_NOW, move |_, cx| {
                let payload = json!({ "id": id });
                let _ = screen.update(cx, |this, cx| {
                    this.act("scheduledTasks.runNow", payload, cx);
                });
            });
        }
        let question = Question {
            title: copy::DELETE_TITLE.replace("{title}", &title).into(),
            description: copy::CANNOT_UNDO.into(),
            confirm: copy::DELETE_TASK.into(),
            destructive: true,
        };
        let deleted = id.clone();
        menu = menu.item(copy::DELETE_TASK, move |window, cx| {
            let (screen, id) = (screen.clone(), deleted.clone());
            ask(window, cx, question.clone(), move |_, cx| {
                let payload = json!({ "id": id });
                let _ = screen.update(cx, |this, cx| {
                    this.act("scheduledTasks.delete", payload, cx);
                });
            });
        });
        let mut control = div().flex().items_center().gap_2();
        if let Some(thread) = text(task, "threadId")
            && text(task, "threadMode") != Some("new_thread")
        {
            let thread = thread.to_owned();
            let environment = self.config(cx).and_then(|config| {
                text(&config["environment"], "environmentId").map(str::to_owned)
            });
            if let Some(environment) = environment {
                control = control.child(
                    Button::new(format!("task-thread-{id}"))
                        .label(copy::OPEN_THREAD)
                        .variant(ButtonVariant::Link)
                        .size(ButtonSize::Xs)
                        .on_click(move |_, _, cx| {
                            crate::shell::navigate(format!("/{environment}/{thread}"), cx);
                        }),
                );
            }
        }
        let mut row = SettingsRow::new(format!("task-{id}"), title)
            .status(status)
            .control(control.child(toggle).child(menu));
        if let Some((label, variant)) = text(task, "lastRunStatus").and_then(run_status) {
            row = row.title_suffix(
                Badge::new(SharedString::from(format!("task-run-{id}")), label).variant(variant),
            );
        }
        row
    }

    fn list_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let projects = self.projects(cx);
        let options: Vec<SelectOption> = std::iter::once(SelectOption::new("", copy::ALL_PROJECTS))
            .chain(projects.iter().filter_map(|project| {
                let id = text(project, "id")?.to_owned();
                Some(SelectOption::new(id, text(project, "title")?.to_owned()))
            }))
            .collect();
        let filter = self.form.select(
            "shown",
            options,
            self.project.as_deref().unwrap_or_default(),
            window,
            cx,
            |this: &mut Self, id, _, cx| {
                this.project = Some(id).filter(|id| !id.is_empty());
                cx.notify();
            },
        );
        let add = Button::new("task-new")
            .label(copy::NEW_TASK)
            .icon(IconName::Plus)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Xs)
            .disabled(!self.can_operate(cx))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.edit(None, window, cx);
            }));
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(192.))
                    .child(Select::new("task-project-filter", filter).aria_label(copy::PROJECT)),
            )
            .child(add);
        let mut section = SettingsSection::new("scheduled-tasks", copy::TITLE)
            .variant(SettingsSectionVariant::Plain)
            .header_action(header);
        let Some(tasks) = &self.tasks else {
            return match &self.failed {
                Some(error) => section.child(
                    SettingsRow::new("tasks-failed", copy::COULD_NOT_LOAD)
                        .description(error.clone()),
                ),
                None => section.child(SettingsRow::new("tasks-loading", copy::LOADING_TASKS)),
            };
        };
        let shown: Vec<&Value> = tasks
            .iter()
            .filter(|task| {
                self.project.is_none() || text(task, "projectId") == self.project.as_deref()
            })
            .collect();
        if shown.is_empty() {
            return section.child(
                SettingsRow::new("tasks-none", copy::NO_TASKS).description(copy::NO_TASKS_MATCH),
            );
        }
        for task in shown {
            section = section.child(self.row(task, cx));
        }
        section
    }
}

mod dialogs;

impl Render for ScheduledTasksScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let mut page = SettingsPageContainer::new("settings-scheduled-tasks-page");
        let state = ServerState::read(cx);
        let blocked = state.notice().filter(|_| self.recorded.is_none());
        if let (Some(notice), None) = (&self.notice, &self.open) {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        page = match blocked {
            Some(blocked) => page.child(blocked),
            None => page.child(self.list_section(window, cx)),
        };
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-scheduled-tasks")
                .size_full()
                .overflow_y_scroll()
                .bg(theme.colors.background)
                .text_color(theme.colors.foreground)
                .child(page),
        );
        if let Some(dialog) = self.dialog(window, cx) {
            root = root.child(dialog);
        }
        root
    }
}
