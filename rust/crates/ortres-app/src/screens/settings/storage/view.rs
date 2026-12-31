//! The Storage page, built from the shared settings controls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::Disableable as _;
use gpui_kit::component::input::{InputEvent, InputState, NumberInput};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::model::{CleanupEntry, CleanupReport, DatabaseNotice, format_bytes};
use super::{CleanupState, LoadState, OnMutation, StorageModel, copy};
use crate::data::{ENVIRONMENT_MAINTAIN, SETTINGS_WRITE};
use crate::live::commands::reason;
use crate::live::{self, Live};
use crate::screens::settings::connected::{
    Notice, ServerState, holds_scope, ready_config, update_settings,
};
use crate::theme::Theme;
use crate::ui::{
    AlertDialog, Button, ButtonSize, ButtonVariant, Choice, InputField, SettingResetButton,
    SettingsGroup, SettingsPageContainer, SettingsRow, SettingsSection, SettingsSectionVariant,
    Spinner, Switch,
};

const LOCATION: &str = "worktreesDirectory";
/// The age a rule starts from when it is switched on, as in the web app.
const FIRST_AGE: &str = "8";

pub struct StorageScreen {
    theme: Theme,
    model: StorageModel,
    on_mutation: OnMutation,
    inputs: HashMap<&'static str, (Entity<InputState>, Subscription)>,
    /// The rule that was switched on and has no saved age yet.
    enabling: Option<&'static str>,
    advanced_open: bool,
    last_run_open: bool,
    /// Present in the running app, which reads the server; the pictures have none.
    server: Option<Server>,
    notice: Option<Notice>,
}

struct Server {
    /// What the page changed and has not sent yet.
    queue: Arc<Mutex<Vec<Value>>>,
    settings: Value,
    report: Option<Task<()>>,
    database: Option<Task<()>>,
    _live: Subscription,
}

impl StorageScreen {
    pub fn new(theme: Theme, model: StorageModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            inputs: HashMap::new(),
            enabling: None,
            advanced_open: false,
            last_run_open: false,
            server: None,
            notice: None,
        }
    }

    /// The page of the server this app is connected to.
    pub fn connected(cx: &mut Context<Self>) -> Self {
        let queue = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&queue);
        let on_mutation: OnMutation = Arc::new(move |action| {
            if let Ok(mut queue) = sink.lock() {
                queue.push(action.clone());
            }
        });
        let mut screen = Self::new(
            Theme::installed(cx).clone(),
            StorageModel::default(),
            on_mutation,
        );
        screen.server = Some(Server {
            queue,
            settings: Value::Null,
            report: None,
            database: None,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        });
        screen.sync(cx);
        screen
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let (Some(server), Some(config)) = (&mut self.server, ready_config(cx)) else {
            return;
        };
        self.model.can_write = holds_scope(SETTINGS_WRITE, cx);
        self.model.environment_label = config["environment"]["label"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if server.settings != config["settings"] {
            server.settings = config["settings"].clone();
            self.model.apply(&server.settings);
            self.inputs.clear();
            self.enabling = None;
        }
        if server.report.is_none() {
            self.model.report_loading = true;
            server.report = Some(live::follow(
                cx,
                "server.getStorageCleanupReport",
                json!({}),
                |this: &mut Self, report, cx| {
                    this.model.report =
                        (!report.is_null()).then(|| CleanupReport::from_json(&report));
                    this.model.report_loading = false;
                    this.model.report_failed = false;
                    cx.notify();
                },
                |this, error, cx| {
                    if let Some(server) = &mut this.server {
                        server.report = None;
                    }
                    this.model.report_loading = false;
                    this.model.report_failed = error.is_some();
                    cx.notify();
                },
            ));
        }
        if server.database.is_none() {
            server.database = Some(live::follow(
                cx,
                "server.getDatabaseStorage",
                json!({}),
                |this: &mut Self, status, cx| {
                    this.model.database = DatabaseNotice::from_status(&status);
                    if !holds_scope(ENVIRONMENT_MAINTAIN, cx)
                        && let Some(database) = &mut this.model.database
                    {
                        database.can_reclaim = false;
                    }
                    cx.notify();
                },
                |this, _, _| {
                    if let Some(server) = &mut this.server {
                        server.database = None;
                    }
                },
            ));
        }
    }

    /// Sends what the model has asked of the server.
    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(server) = &self.server else {
            return;
        };
        let actions: Vec<Value> = match server.queue.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            Err(_) => return,
        };
        for action in actions {
            match action["type"].as_str() {
                Some("updateSettings") => {
                    update_settings(
                        cx,
                        action["patch"].clone(),
                        |this: &mut Self, answer, cx| {
                            if let Err(error) = answer {
                                this.notice = Some(Notice::error(copy::NOT_SAVED, reason(&error)));
                                // The server kept the old value, so the page shows it again.
                                if let Some(server) = &mut this.server {
                                    server.settings = Value::Null;
                                }
                                this.sync(cx);
                                cx.notify();
                            }
                        },
                    );
                }
                Some("runStorageCleanup") => live::call(
                    cx,
                    "server.runStorageCleanup",
                    json!({}),
                    |this: &mut Self, answer, cx| match answer {
                        Ok(report) => this
                            .dispatch(json!({ "type": "cleanupFinished", "report": report }), cx),
                        Err(error) => {
                            this.notice = Some(Notice::error(copy::CLEANUP_FAILED, reason(&error)));
                            this.dispatch(json!({ "type": "cleanupFailed" }), cx);
                        }
                    },
                ),
                Some("reclaimDatabaseSpace") => live::call(
                    cx,
                    "server.reclaimDatabaseSpace",
                    json!({}),
                    |this: &mut Self, answer, cx| {
                        if let Err(error) = answer {
                            this.model.reclaim_requested = false;
                            let title = copy::RECLAIM_NOT_STARTED
                                .replace("{environment}", &this.model.environment_label);
                            this.notice = Some(Notice::error(title, reason(&error)));
                            cx.notify();
                        }
                    },
                ),
                _ => {}
            }
        }
    }

    pub fn model(&self) -> &StorageModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
        self.flush(cx);
        cx.notify();
    }

    fn update(&mut self, patch: Value, cx: &mut Context<Self>) {
        self.model.update(patch, &self.on_mutation);
        self.flush(cx);
        cx.notify();
    }

    /// The text field of a setting, kept while its stored value does not change under it.
    fn input(
        &mut self,
        key: &'static str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((input, _)) = self.inputs.get(key) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            let state = InputState::new(window, cx).default_value(value);
            match key {
                LOCATION => state.placeholder(copy::DEFAULT),
                "worktreeSettledAfterDays" => state.min(0.).max(3650.).step(1.),
                _ => state.min(1.).max(3650.).step(1.),
            }
        });
        let subscription = cx.subscribe_in(&input, window, move |this, input, event, _, cx| {
            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                let text = input.read(cx).value();
                this.commit(key, &text, cx);
            }
        });
        self.inputs.insert(key, (input.clone(), subscription));
        input
    }

    fn commit(&mut self, key: &'static str, text: &str, cx: &mut Context<Self>) {
        if key == LOCATION {
            let folder = text.trim();
            if folder != self.model.worktrees_directory {
                self.update(json!({ "worktreesDirectory": folder }), cx);
            }
        } else {
            self.model.commit_retention(key, text, &self.on_mutation);
            if self.enabling == Some(key) {
                self.enabling = None;
            }
            self.flush(cx);
        }
        cx.notify();
    }

    fn switch(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        patch: fn(bool) -> Value,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(format!("storage-{id}"))
            .checked(checked)
            .disabled(!self.model.can_mutate())
            .aria_label(label)
            .on_change(cx.listener(move |this, next: &bool, _: &mut Window, cx| {
                this.update(patch(*next), cx);
            }))
    }

    /// `row` with a reset button while its value is not the default.
    fn resettable(
        &self,
        row: SettingsRow,
        id: &'static str,
        label: &'static str,
        is_default: bool,
        patch: Value,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        if is_default || !self.model.can_mutate() {
            return row;
        }
        row.reset_action(
            SettingResetButton::new(format!("storage-reset-{id}"), label).on_click(cx.listener(
                move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.inputs.remove(LOCATION);
                    this.update(patch.clone(), cx);
                },
            )),
        )
    }

    fn switch_row(
        &self,
        id: &'static str,
        title: &'static str,
        description: &'static str,
        checked: bool,
        patch: fn(bool) -> Value,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let control = self.switch(id, title, checked, patch, cx);
        SettingsRow::new(format!("storage-{id}"), title)
            .description(description)
            .control(control)
    }

    /// A rule that is off, or on with an age in days.
    fn retention_row(
        &mut self,
        key: &'static str,
        title: &'static str,
        description: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let stored = self.model.retention(key);
        let on = stored.is_some() || self.enabling == Some(key);
        let enabled = self.model.can_mutate();
        let age = if on {
            let value = stored.map_or_else(|| FIRST_AGE.to_owned(), |days| days.to_string());
            let input = self.input(key, value, window, cx);
            div()
                .w(px(140.))
                .child(
                    NumberInput::new(&input)
                        .small()
                        .disabled(!enabled)
                        .suffix(div().text_xs().child(copy::DAYS))
                        .accessibility_label(title),
                )
                .into_any_element()
        } else {
            div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(copy::OFF)
                .into_any_element()
        };
        let switch = Switch::new(format!("storage-{key}"))
            .checked(on)
            .disabled(!enabled)
            .aria_label(title)
            .on_change(cx.listener(move |this, next: &bool, window, cx| {
                this.inputs.remove(key);
                if *next {
                    this.enabling = Some(key);
                    let input = this.input(key, FIRST_AGE.to_owned(), window, cx);
                    input.update(cx, |input, cx| input.focus(window, cx));
                } else {
                    this.enabling = None;
                    this.model.set_retention(key, None, &this.on_mutation);
                    this.flush(cx);
                }
                cx.notify();
            }));
        SettingsRow::new(format!("storage-{key}"), title)
            .description(description)
            .control(div().flex().items_center().gap_3().child(age).child(switch))
    }

    fn updates(&self, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let checks = self.switch_row(
            "provider-checks",
            copy::CHECK_PROVIDER_VERSIONS,
            copy::PROVIDER_CHECKS_DESCRIPTION,
            model.enable_provider_update_checks,
            |next| json!({ "enableProviderUpdateChecks": next }),
            cx,
        );
        let resume = self.switch_row(
            "continue-threads",
            copy::CONTINUE_THREADS_TITLE,
            copy::CONTINUE_THREADS,
            model.continue_threads_after_server_update,
            |next| json!({ "continueThreadsAfterServerUpdate": next }),
            cx,
        );
        SettingsSection::new("storage-updates", copy::UPDATES)
            .child(self.resettable(
                checks,
                "provider-checks",
                copy::RESET_PROVIDER_CHECKS,
                model.enable_provider_update_checks,
                json!({ "enableProviderUpdateChecks": true }),
                cx,
            ))
            .child(self.resettable(
                resume,
                "continue-threads",
                copy::RESET_CONTINUE_THREADS,
                !model.continue_threads_after_server_update,
                json!({ "continueThreadsAfterServerUpdate": false }),
                cx,
            ))
    }

    fn background(&self, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let mut options = vec![
            ("balanced", copy::BALANCED),
            ("performance", copy::PERFORMANCE),
            ("battery-saver", copy::BATTERY_SAVER),
        ];
        // The dialog that sets custom intervals is only in the web app.
        if model.background_is_advanced() {
            options.push(("custom", copy::ADVANCED));
        }
        let profile = |profile: &str| {
            json!({ "backgroundActivity": {
                "schemaVersion": 1, "profile": profile, "overrides": {},
            } })
        };
        let choice = Choice::new("storage-background", model.background_profile.clone())
            .options(options)
            .disabled(!model.can_mutate())
            .aria_label(copy::BACKGROUND_ACTIVITY_PROFILE)
            .on_pick(
                cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                    if value.as_ref() != "custom" {
                        this.update(profile(value), cx);
                    }
                }),
            );
        let activity = SettingsRow::new("storage-background", copy::BACKGROUND_ACTIVITY)
            .description(model.background_description())
            .control(choice);
        let awake = self.switch_row(
            "keep-awake",
            copy::KEEP_AWAKE,
            copy::KEEP_AWAKE_DESCRIPTION,
            model.keep_awake_while_agents_work,
            |next| json!({ "keepAwakeWhileAgentsWork": next }),
            cx,
        );
        SettingsSection::new("storage-background-activity", copy::BACKGROUND_ACTIVITY)
            .child(self.resettable(
                activity,
                "background",
                copy::RESET_BACKGROUND_ACTIVITY,
                model.background_profile == "balanced",
                profile("balanced"),
                cx,
            ))
            .child(self.resettable(
                awake,
                "keep-awake",
                copy::RESET_KEEP_AWAKE,
                model.keep_awake_while_agents_work,
                json!({ "keepAwakeWhileAgentsWork": true }),
                cx,
            ))
    }

    fn database(&self, cx: &mut Context<Self>) -> Option<SettingsSection> {
        let database = self.model.database.as_ref()?;
        if self.model.database_dismissed {
            return None;
        }
        let reclaimable = database.can_reclaim && self.model.can_mutate();
        let title = copy::AMOUNT_ON
            .replace("{amount}", &format_gib(database.amount_bytes))
            .replace("{environment}", &self.model.environment_label);
        let dismiss = Button::new("storage-database-dismiss")
            .label(copy::DISMISS)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Xs)
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.model.database_dismissed = true;
                cx.notify();
            }));
        let (description, action) = if reclaimable {
            let description = match &database.reclaim_failure {
                Some(reason) => copy::RECLAIM_FAILED.replace("{reason}", reason),
                None => copy::RECLAIM_OFFLINE
                    .replace("{minutes}", &database.restart_minutes.to_string()),
            };
            let restarting = self.model.reclaim_requested && database.reclaim_failure.is_none();
            let reclaim = Button::new("storage-reclaim")
                .label(if restarting {
                    copy::RESTARTING
                } else {
                    copy::RECLAIM
                })
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(restarting)
                .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                    this.dispatch(json!({ "type": "openReclaimConfirm" }), cx);
                }));
            (description, reclaim)
        } else {
            let command = database.compact_command.clone();
            let copy_button = Button::new("storage-copy-command")
                .label(copy::COPY_COMMAND)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                });
            (database.compact_command.clone(), copy_button)
        };
        let intro = SettingsRow::new("storage-database-intro", copy::RECLAIM_DATABASE_SPACE)
            .description(if reclaimable {
                copy::DATABASE_HOLD_SPACE
            } else {
                copy::RUN_COMMAND
            });
        let machine = SettingsRow::new("storage-database-machine", title)
            .description(description)
            .control(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(action)
                    .child(dismiss),
            );
        Some(
            SettingsSection::new("storage-database", copy::DATABASE)
                .child(intro)
                .child(machine),
        )
    }

    fn artifacts(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        SettingsSection::new("storage-artifacts", copy::ARTIFACTS_AND_LOGS)
            .child(self.retention_row(
                "browserArtifactsAfterDays",
                copy::OLD_ARTIFACTS,
                copy::OLD_ARTIFACTS_DESCRIPTION,
                window,
                cx,
            ))
            .child(self.retention_row(
                "logsAfterDays",
                copy::OLD_LOGS,
                copy::OLD_LOGS_DESCRIPTION,
                window,
                cx,
            ))
    }

    fn creation(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let folder = self.model.worktrees_directory.clone();
        let input = self.input(LOCATION, folder.clone(), window, cx);
        let location = SettingsRow::new("storage-worktree-location", copy::WORKTREE_LOCATION)
            .description(copy::WORKTREE_LOCATION_DESCRIPTION)
            .control(
                div().w(px(256.)).child(
                    InputField::new("storage-worktree-location-input", input)
                        .disabled(!self.model.can_mutate())
                        .aria_label(copy::WORKTREE_LOCATION),
                ),
            );
        SettingsSection::new("storage-creation", copy::CREATION).child(self.resettable(
            location,
            "worktree-location",
            copy::RESET_WORKTREE_LOCATION,
            folder.is_empty(),
            json!({ "worktreesDirectory": "" }),
            cx,
        ))
    }

    fn rules(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsGroup {
        let rules = self.model.rules.clone();
        let mut group = SettingsGroup::new("storage-rules")
            .child(self.switch_row(
                "on-delete",
                copy::ON_DELETE,
                copy::ON_DELETE_DESCRIPTION,
                rules.on_delete,
                |next| json!({ "storageCleanup": { "worktreeOnDelete": next } }),
                cx,
            ))
            .child(self.switch_row(
                "on-merge",
                copy::ON_MERGE,
                copy::ON_MERGE_DESCRIPTION,
                rules.on_merge,
                |next| json!({ "storageCleanup": { "worktreeOnMerge": next } }),
                cx,
            ))
            .child(self.retention_row(
                "worktreeAfterDays",
                copy::INACTIVE,
                copy::INACTIVE_DESCRIPTION,
                window,
                cx,
            ))
            .child(self.fold(
                "storage-advanced",
                copy::ADVANCED,
                None,
                self.advanced_open,
                |this| this.advanced_open = !this.advanced_open,
                cx,
            ));
        if !self.advanced_open {
            return group;
        }
        let keep_when = Choice::new("storage-keep-when", rules.keep_when.clone())
            .options([
                ("any-local-files", copy::ANY_LOCAL_FILES),
                ("uncommitted-changes", copy::UNCOMMITTED_CHANGES),
                ("tracked-changes", copy::TRACKED_CHANGES),
            ])
            .disabled(!self.model.can_mutate())
            .aria_label(copy::KEEP_WHEN)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    this.update(
                        json!({ "storageCleanup": { "worktreeKeepWhen": value.as_ref() } }),
                        cx,
                    );
                }),
            );
        group = group
            .child(self.retention_row(
                "worktreeSettledAfterDays",
                copy::SETTLED,
                copy::SETTLED_DESCRIPTION,
                window,
                cx,
            ))
            .child(self.switch_row(
                "unchanged",
                copy::UNCHANGED,
                copy::UNCHANGED_DESCRIPTION,
                rules.unchanged,
                |next| json!({ "storageCleanup": { "worktreeUnchanged": next } }),
                cx,
            ))
            .child(
                SettingsRow::new("storage-keep-when", copy::KEEP_WHEN)
                    .description(self.model.keep_when_description())
                    .control(keep_when),
            );
        group
    }

    /// The line that opens and closes a folded part of a card.
    fn fold(
        &self,
        id: &'static str,
        title: &'static str,
        summary: Option<String>,
        open: bool,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let muted = self.theme.colors.muted_foreground;
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .min_h_11()
            .px_4()
            .cursor_pointer()
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .small()
                .text_color(muted),
            )
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .when_some(summary, |this, summary| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(muted)
                        .child(summary),
                )
            })
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    toggle(this);
                    cx.notify();
                }),
            )
    }

    fn report_row(&self, entry: &CleanupEntry, cx: &App) -> Div {
        let muted = self.theme.colors.muted_foreground;
        let facts = [
            (copy::MACHINE, Some(&self.model.environment_label)),
            (copy::PROJECT, entry.project_path.as_ref()),
            (copy::FOLDER, entry.path.as_ref()),
            (copy::THREAD, entry.thread_title.as_ref()),
        ];
        let details = div()
            .flex()
            .flex_col()
            .gap_1()
            .pl_3()
            .border_l_1()
            .border_color(cx.theme().border.opacity(0.6))
            .children(facts.into_iter().filter_map(|(label, value)| {
                value.map(|value| {
                    div()
                        .flex()
                        .gap_3()
                        .child(div().w(px(64.)).flex_none().child(label))
                        .child(div().flex_1().min_w_0().child(value.clone()))
                })
            }));
        let removed = entry.outcome == "removed";
        let size = (removed || (entry.outcome == "kept" && entry.bytes.is_some()))
            .then(|| entry.bytes.map(format_bytes))
            .flatten();
        div()
            .flex()
            .flex_wrap()
            .items_start()
            .justify_between()
            .gap_x_8()
            .gap_y_2()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .flex_1()
                    .min_w(px(200.))
                    .text_xs()
                    .text_color(muted)
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(self.theme.colors.foreground)
                            .child(entry.name()),
                    )
                    .child(
                        div()
                            .when(entry.outcome == "failed", |this| {
                                this.text_color(self.theme.colors.destructive)
                            })
                            .child(entry.reason.clone()),
                    )
                    .child(details),
            )
            .when_some(size, |this, size| {
                this.child(div().flex_none().text_xs().text_color(muted).child(size))
            })
    }

    fn cleanup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let rules = self.rules(window, cx);
        let running = self.model.cleanup_state == CleanupState::Running;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64);
        let delete_now = SettingsGroup::new("storage-delete").child(
            SettingsRow::new("storage-delete-now", copy::DELETE_NOW)
                .description(self.model.delete_now_description(now_ms))
                .control(
                    Button::new("storage-cleanup-now")
                        .label(if running {
                            copy::DELETING
                        } else {
                            copy::DELETE_NOW
                        })
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .disabled(running || !self.model.can_mutate())
                        .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                            this.dispatch(json!({ "type": "runCleanup" }), cx);
                        })),
                ),
        );
        let mut section = SettingsSection::new("storage-cleanup", copy::CLEANUP)
            .variant(SettingsSectionVariant::Plain)
            .child(rules)
            .child(delete_now);
        if let Some(report) = &self.model.report {
            let header = self.fold(
                "storage-last-run",
                copy::LAST_RUN,
                Some(report.counts_label()),
                self.last_run_open,
                |this| this.last_run_open = !this.last_run_open,
                cx,
            );
            let mut last_run = SettingsGroup::new("storage-report").child(header);
            if self.last_run_open {
                for entry in &report.entries {
                    last_run = last_run.child(self.report_row(entry, cx));
                }
                let note = if report.omitted > 0 {
                    Some(
                        copy::MORE_RESULTS
                            .replace("{count}", &report.omitted.to_string())
                            .replace("{environment}", &self.model.environment_label),
                    )
                } else {
                    report.entries.is_empty().then(|| {
                        format!(
                            "{}: {}",
                            self.model.environment_label,
                            copy::NOTHING_NEEDED_CLEANUP
                        )
                    })
                };
                if let Some(note) = note {
                    last_run = last_run.child(
                        div()
                            .px_4()
                            .py_3()
                            .text_xs()
                            .text_color(self.theme.colors.muted_foreground)
                            .child(note),
                    );
                }
            }
            section = section.child(last_run);
        }
        section
    }

    fn reclaim_dialog(&self, cx: &mut Context<Self>) -> Option<AlertDialog> {
        let database = self.model.database.as_ref()?;
        let fill = |template: &str| {
            template
                .replace("{amount}", &format_gib(database.amount_bytes))
                .replace("{environment}", &self.model.environment_label)
                .replace("{minutes}", &database.restart_minutes.to_string())
        };
        Some(
            AlertDialog::new("storage-reclaim-dialog")
                .open(self.model.reclaim_confirm_open)
                .title(fill(copy::RECLAIM_TITLE))
                .description(fill(copy::RECLAIM_BODY))
                .cancel_label(copy::CANCEL)
                .confirm_label(copy::RESTART_AND_RECLAIM)
                .on_cancel(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                    this.dispatch(json!({ "type": "closeReclaimConfirm" }), cx);
                }))
                .on_confirm(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                    this.dispatch(json!({ "type": "confirmReclaim" }), cx);
                })),
        )
    }

    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsPageContainer {
        let mut page = SettingsPageContainer::new("settings-storage-page");
        let muted = self.theme.colors.muted_foreground;
        match self.model.state {
            LoadState::Loading => return page.child(Spinner::new("storage-loading")),
            LoadState::Failed | LoadState::Disconnected => {
                return page.child(div().text_sm().text_color(muted).child(
                    if self.model.state == LoadState::Failed {
                        "An error occurred."
                    } else {
                        copy::COULD_NOT_LOAD_LAST_RUN
                    },
                ));
            }
            LoadState::NoPermission | LoadState::Ready => {}
        }
        let history =
            SettingsSection::new("storage-history", copy::AGENT_HISTORY).child(self.switch_row(
                "history",
                copy::AGENT_HISTORY_IMPORT,
                copy::AGENT_HISTORY_DESCRIPTION,
                self.model.enable_agent_history_import,
                |next| json!({ "enableAgentHistoryImport": next }),
                cx,
            ));
        page = page
            .child(history)
            .child(self.updates(cx))
            .child(self.background(cx));
        if let Some(database) = self.database(cx) {
            page = page.child(database);
        }
        let diagnostics = SettingsSection::new("storage-diagnostics", copy::DIAGNOSTICS).child(
            SettingsRow::new("storage-diagnostics-row", copy::DIAGNOSTICS)
                .description(copy::DIAGNOSTICS_DESCRIPTION)
                .control(
                    Button::new("storage-view-diagnostics")
                        .label(copy::VIEW_DIAGNOSTICS)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(|_, _, cx| {
                            crate::shell::navigate("/settings/diagnostics", cx);
                        }),
                ),
        );
        page.child(self.artifacts(window, cx))
            .child(self.creation(window, cx))
            .child(self.cleanup(window, cx))
            .child(diagnostics)
    }
}

/// Freed space as the web notice writes it.
fn format_gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / (1u64 << 30) as f64)
}

impl Render for StorageScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_some() {
            self.theme = Theme::installed(cx).clone();
        }
        let blocked = ServerState::read(cx)
            .notice()
            .filter(|_| self.server.is_some());
        let mut page = match blocked {
            Some(blocked) => SettingsPageContainer::new("settings-storage-page").child(blocked),
            None => self.page(window, cx),
        };
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let dialog = self.reclaim_dialog(cx);
        div()
            .relative()
            .size_full()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(
                div()
                    .id("settings-storage")
                    .size_full()
                    .overflow_y_scroll()
                    .child(page),
            )
            .children(dialog)
    }
}
