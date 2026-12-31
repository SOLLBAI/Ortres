//! Settings → Chat and Settings → Threads (S10): `ChatSettingsPanel` and `ThreadsSettingsPanel`
//! of `SettingsPanels.tsx`.

mod snooze;
mod strings;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{Form, Notice, ServerState, TextField, flag, reset_button, row_input, text};
use super::fields::{self, Page, Place, Setting, Stored};
use super::model_choice::ModelChoice;
use crate::live::Live;
use crate::screens::thread::composer::model::catalog::starting_selection;
use crate::screens::thread::timeline::clock;
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, IconButton, SettingsPageContainer, SettingsSection,
    Switch,
};

use snooze::{DEFAULTS, Editor, MOST_PRESETS, Preset, UNITS};
use strings as copy;

const SNOOZE: &str = "snoozePresets";
const TEXT_MODEL: &str = "textGenerationModelSelection";
const DAYS: &str = "sidebarAutoSettleAfterDays";
const MODIFIER: &str = if cfg!(target_os = "macos") {
    "⌘"
} else {
    "Ctrl"
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Chat,
    Threads,
}

pub struct ChatScreen {
    panel: Panel,
    recorded: Option<Stored>,
    form: Form,
    notice: Option<Notice>,
    is_advanced_open: bool,
    snooze: Editor,
    snooze_focus: FocusHandle,
    /// The page's scroll, and where its parts lie.
    scroll: ScrollHandle,
    parts: ScrollHandle,
    /// The address asks for the snooze options, which are not scrolled to yet.
    reveal_snooze: bool,
    _events: Vec<Subscription>,
}

impl Page for ChatScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }

    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

fn setting(
    place: Place,
    key: &'static str,
    title: &'static str,
    description: impl Into<SharedString>,
    default: Value,
    reset: Option<&'static str>,
) -> Setting {
    Setting {
        key,
        title,
        description: description.into(),
        place,
        default,
        reset,
    }
}

/// Minutes since 1970 on this computer's clock.
fn local_minutes() -> i64 {
    let now = clock::now_ms();
    (now + clock::local_offset(now)).div_euclid(60_000)
}

fn default_text_model() -> Value {
    json!({
        "instanceId": "codex",
        "model": "gpt-6-luna",
        "options": [{ "id": "reasoningEffort", "value": "low" }],
    })
}

/// A configured model, where `null` means none.
fn model_of(settings: &Value, key: &str) -> Option<Value> {
    settings.get(key).filter(|it| it.is_object()).cloned()
}

impl ChatScreen {
    pub fn new(panel: Panel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snooze_focus = cx.focus_handle();
        // Rows move only when the person is done with the list, never under the pointer.
        let left = cx.on_focus_out(&snooze_focus, window, |this, _, _, cx| {
            this.snooze.sort(this.now());
            cx.notify();
        });
        Self {
            panel,
            recorded: None,
            form: Form::default(),
            notice: None,
            is_advanced_open: false,
            snooze: Editor::default(),
            snooze_focus,
            scroll: ScrollHandle::new(),
            parts: ScrollHandle::new(),
            reveal_snooze: false,
            _events: vec![left, cx.observe_global::<Live>(|_, cx| cx.notify())],
        }
    }

    pub fn recorded(panel: Panel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let stored = Stored {
            device: recorded["preferences"].clone(),
            config: Some(Arc::new(recorded["config"].clone())),
            can_write: true,
        };
        Self {
            recorded: Some(stored),
            is_advanced_open: true,
            ..Self::new(panel, window, cx)
        }
    }

    fn now(&self) -> i64 {
        // Monday 2024-01-01, 10:00.
        const RECORDED: i64 = 19_723 * 24 * 60 + 600;
        self.recorded
            .as_ref()
            .map_or_else(local_minutes, |_| RECORDED)
    }

    fn chat(&mut self, stored: &Stored, cx: &mut Context<Self>) -> Vec<SettingsSection> {
        let device = |key, title, description: SharedString, default, reset| {
            setting(Place::Device, key, title, description, default, reset)
        };
        let shortcut = device(
            "sendShortcut",
            copy::SEND_SHORTCUT,
            copy::SEND_SHORTCUT_DESC.into(),
            json!("enter"),
            Some(copy::RESET_SEND_SHORTCUT),
        );
        let shortcuts = [
            ("enter", "Enter".into()),
            (
                "mod-enter-multiline",
                copy::modifier_enter_multiline(MODIFIER).into(),
            ),
            ("mod-enter", copy::modifier_enter_always(MODIFIER).into()),
        ];
        let follow_up = device(
            "followUpBehavior",
            copy::FOLLOW_UP,
            copy::follow_up_desc(MODIFIER, stored.value(&shortcut).as_str()).into(),
            json!("steer"),
            Some(copy::RESET_FOLLOW_UP),
        );
        let mut side = device(
            "sideThreadOpenTarget",
            copy::SIDE_THREADS_OPEN,
            SharedString::default(),
            json!("panel"),
            Some(copy::RESET_SIDE_THREADS),
        );
        side.description = copy::side_threads_desc(MODIFIER, stored.value(&side) == "main").into();
        let skills = device(
            "showSkillsInSlashMenu",
            copy::SKILLS_SLASH,
            copy::SKILLS_SLASH_DESC.into(),
            json!(true),
            Some(copy::RESET_SKILLS_SLASH),
        );
        let advanced = vec![fields::switch(&skills, stored, cx).into_any_element()];
        let rich_text = device(
            "composerRichTextEnabled",
            copy::RICH_TEXT,
            copy::RICH_TEXT_DESC.into(),
            json!(true),
            Some(copy::RESET_RICH_TEXT),
        );
        let tools = device(
            "toolCallVisibility",
            copy::TOOL_CALLS,
            copy::TOOL_CALLS_DESC.into(),
            json!("showAll"),
            Some(copy::RESET_TOOL_CALLS),
        );
        let announcements = device(
            "screenReaderAnnouncements",
            copy::SR_ANNOUNCEMENTS,
            copy::SR_ANNOUNCEMENTS_DESC.into(),
            json!("status"),
            Some(copy::RESET_SR_ANNOUNCEMENTS),
        );
        let window_title = device(
            "screenReaderWindowTitle",
            copy::SR_TITLE,
            copy::SR_TITLE_DESC.into(),
            json!(false),
            Some(copy::RESET_SR_TITLE),
        );
        vec![
            SettingsSection::new("composer", copy::SECTION_COMPOSER)
                .child(fields::switch(&rich_text, stored, cx))
                .child(fields::choice(&shortcut, &shortcuts, stored, cx))
                .child(self.advanced(advanced, cx)),
            SettingsSection::new("follow-ups", copy::SECTION_FOLLOW_UPS).child(fields::choice(
                &follow_up,
                &[("queue", copy::QUEUE.into()), ("steer", copy::STEER.into())],
                stored,
                cx,
            )),
            SettingsSection::new("side-threads", copy::SECTION_SIDE_THREADS).child(fields::choice(
                &side,
                &[
                    ("panel", copy::SIDE_PANEL.into()),
                    ("main", copy::MAIN_VIEW.into()),
                ],
                stored,
                cx,
            )),
            SettingsSection::new("activity", copy::SECTION_ACTIVITY).child(fields::choice(
                &tools,
                &[
                    ("showAll", copy::SHOW_ALL.into()),
                    ("hideSuccessful", copy::HIDE_SUCCESSFUL.into()),
                    ("hideAll", copy::HIDE_ALL.into()),
                    ("zen", copy::ZEN.into()),
                ],
                stored,
                cx,
            )),
            SettingsSection::new("screen-reader", copy::SECTION_SCREEN_READER)
                .child(fields::choice(
                    &announcements,
                    &[
                        ("status", copy::STATUS_ONLY.into()),
                        ("messages", copy::STATUS_AND_MESSAGES.into()),
                        ("everything", copy::EVERYTHING.into()),
                    ],
                    stored,
                    cx,
                ))
                .child(fields::switch(&window_title, stored, cx)),
        ]
    }

    fn advanced(&self, rows: Vec<AnyElement>, cx: &mut Context<Self>) -> Div {
        fields::advanced(
            "advanced",
            rows,
            self.is_advanced_open,
            cx,
            |this: &mut Self| {
                this.is_advanced_open = !this.is_advanced_open;
            },
        )
    }

    fn threads(
        &mut self,
        stored: &Stored,
        config: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingsSection> {
        vec![
            self.new_projects(stored, window, cx),
            self.new_threads(stored, config, window, cx),
            SettingsSection::new("snooze", copy::SECTION_SNOOZE)
                .child(self.snooze_rows(stored, window, cx)),
            self.usage_limits(stored, cx),
            self.auto_settle(stored, config, window, cx),
            self.text_generation(stored, config, window, cx),
        ]
    }

    fn new_projects(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let folder = setting(
            Place::Server,
            "addProjectBaseDirectory",
            copy::STARTS_IN,
            copy::ADD_PROJECT_DIR_DESC,
            json!(""),
            Some(copy::RESET_ADD_PROJECT_DIR),
        );
        let layout = setting(
            Place::Server,
            "ghqCloneLayout",
            copy::GHQ,
            copy::GHQ_DESC,
            json!(false),
            Some(copy::RESET_GHQ),
        );
        SettingsSection::new("new-projects", copy::SECTION_NEW_PROJECTS)
            .child(fields::text(self, &folder, "~/", stored, window, cx))
            .child(fields::switch(&layout, stored, cx))
    }

    /// The machines a new thread can start on, the one chosen included.
    fn environments(config: &Value, chosen: Option<&str>, cx: &App) -> Vec<(String, String)> {
        let own = &config["environment"];
        let own = text(own, "environmentId").map(|id| (id, text(own, "label").unwrap_or(id)));
        let saved = Live::get(cx).map(Live::saved).unwrap_or_default();
        let known = own
            .into_iter()
            .chain(saved.iter().map(|it| (it.id.as_str(), it.label.as_str())));
        let mut offered = vec![(String::new(), copy::AUTOMATIC.to_owned())];
        offered.extend(known.map(|(id, label)| (id.to_owned(), label.to_owned())));
        if let Some(chosen) = chosen
            && !offered.iter().any(|(id, _)| id == chosen)
        {
            offered.push((chosen.to_owned(), copy::UNAVAILABLE.to_owned()));
        }
        offered
    }

    fn new_threads(
        &mut self,
        stored: &Stored,
        config: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let place = setting(
            Place::Device,
            "defaultThreadEnvironmentId",
            copy::ENVIRONMENT,
            copy::ENVIRONMENT_DESC,
            Value::Null,
            Some(copy::RESET_ENVIRONMENT),
        );
        let chosen = stored.value(&place);
        let screen = cx.weak_entity();
        let environment = fields::row(&place, stored, cx).control(
            Choice::new(
                "default-environment",
                chosen.as_str().unwrap_or_default().to_owned(),
            )
            .options(Self::environments(config, chosen.as_str(), cx))
            .aria_label(copy::DEFAULT_ENVIRONMENT)
            .on_pick(move |id, _, cx| {
                let value = if id.is_empty() {
                    Value::Null
                } else {
                    json!(id.as_ref())
                };
                let _ = screen.update(cx, |this, cx| {
                    fields::save(this, Place::Device, "defaultThreadEnvironmentId", value, cx);
                });
            }),
        );
        let settings = &config["settings"];
        let configured = model_of(settings, "defaultModelSelection");
        let mut model = setting(
            Place::Server,
            "defaultModelSelection",
            copy::MODEL,
            if configured.is_none() {
                copy::MODEL_AUTOMATIC_DESC
            } else {
                copy::MODEL_DESC
            },
            Value::Null,
            Some(copy::RESET_MODEL),
        );
        let fallback = setting(
            Place::Server,
            "fallbackModelSelection",
            copy::FALLBACK_MODEL,
            copy::FALLBACK_MODEL_DESC,
            Value::Null,
            Some(copy::RESET_FALLBACK_MODEL),
        );
        let is_locked = stored.is_locked(Place::Server);
        let selection = configured.or_else(|| starting_selection(config, None));
        let has_models = selection.is_some();
        let model_choice = ModelChoice {
            key: "defaultModelSelection",
            label: copy::MODEL,
            config,
            selection,
            none: None,
            writes_text: false,
            is_locked,
            commit: |this: &mut Self, value, cx| {
                fields::save(this, Place::Server, "defaultModelSelection", value, cx);
            },
        }
        .draw(self, window, cx);
        let fallback_choice = ModelChoice {
            key: "fallbackModelSelection",
            label: copy::FALLBACK_MODEL,
            config,
            selection: model_of(settings, "fallbackModelSelection"),
            none: Some(copy::NONE),
            writes_text: false,
            is_locked,
            commit: |this: &mut Self, value, cx| {
                fields::save(this, Place::Server, "fallbackModelSelection", value, cx);
            },
        }
        .draw(self, window, cx);
        if !has_models {
            model.description = copy::NO_PROVIDERS.into();
        }
        let permissions = setting(
            Place::Server,
            "defaultRuntimeMode",
            copy::PERMISSIONS,
            copy::PERMISSIONS_DESC,
            json!("full-access"),
            Some(copy::RESET_PERMISSIONS),
        );
        let workspace = setting(
            Place::Server,
            "defaultThreadEnvMode",
            copy::WORKSPACE,
            copy::WORKSPACE_DESC,
            Value::Null,
            Some(copy::RESET_WORKSPACE),
        );
        let screen = cx.weak_entity();
        let workspace_mode = stored.value(&workspace);
        let workspace = fields::row(&workspace, stored, cx).control(
            Choice::new(
                "default-workspace",
                workspace_mode.as_str().unwrap_or("local").to_owned(),
            )
            .options([
                ("local", copy::CURRENT_CHECKOUT),
                ("worktree", copy::NEW_WORKTREE),
            ])
            .disabled(is_locked)
            .aria_label(copy::DEFAULT_WORKSPACE)
            .on_pick(move |mode, _, cx| {
                let value = json!(mode.as_ref());
                let _ = screen.update(cx, |this, cx| {
                    fields::save(this, Place::Server, "defaultThreadEnvMode", value, cx);
                });
            }),
        );
        SettingsSection::new("project-defaults", copy::SECTION_NEW_THREADS)
            .child(environment)
            .child(fields::row(&model, stored, cx).control(model_choice))
            .child(fields::row(&fallback, stored, cx).control(fallback_choice))
            .child(fields::choice(
                &permissions,
                &copy::PERMISSION_MODES.map(|(mode, label)| (mode, label.into())),
                stored,
                cx,
            ))
            .child(workspace)
    }

    fn usage_limits(&mut self, stored: &Stored, cx: &mut Context<Self>) -> SettingsSection {
        let resume = setting(
            Place::Server,
            "autoResumeLimitedThreads",
            copy::RESUME_AFTER_LIMITS,
            copy::USAGE_AUTO_RESUME_DESC,
            json!(false),
            None,
        );
        let snooze = setting(
            Place::Server,
            "snoozeLimitedThreads",
            copy::SNOOZE_UNTIL_LIMITS,
            copy::USAGE_SNOOZE_DESC,
            json!(false),
            None,
        );
        SettingsSection::new("usage-limits", copy::SECTION_USAGE_LIMITS)
            .child(fields::switch(&resume, stored, cx))
            .child(fields::switch(&snooze, stored, cx))
    }

    fn auto_settle(
        &mut self,
        stored: &Stored,
        config: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let merged = setting(
            Place::Server,
            "sidebarAutoSettleOnMerge",
            copy::AUTO_SETTLE_MERGED,
            copy::AUTO_SETTLE_MERGE_DESC,
            json!(true),
            Some(copy::RESET_AUTO_SETTLE_MERGE),
        );
        let mut days = setting(
            Place::Server,
            DAYS,
            copy::AUTO_SETTLE_INACTIVE,
            copy::AUTO_SETTLE_INACTIVE_DESC,
            json!(7),
            Some(copy::RESET_AUTO_SETTLE),
        );
        let settles = !stored.value(&days).is_null();
        let screen = cx.weak_entity();
        let inactive = fields::row(&days, stored, cx).control(
            Switch::new("auto-settle-inactive")
                .checked(settles)
                .disabled(stored.is_locked(Place::Server))
                .aria_label(copy::AUTO_SETTLE_INACTIVE)
                .on_change(move |checked, _, cx| {
                    let value = if *checked { json!(7) } else { Value::Null };
                    let _ = screen.update(cx, |this, cx| {
                        fields::save(this, Place::Server, DAYS, value, cx);
                    });
                }),
        );
        let mut section = SettingsSection::new("auto-settle", copy::SECTION_AUTO_SETTLE)
            .child(fields::switch(&merged, stored, cx))
            .child(inactive);
        if settles {
            days.title = copy::AUTO_SETTLE_DAYS;
            days.description = copy::AUTO_SETTLE_DAYS_DESC.into();
            days.reset = None;
            section = section.child(fields::number(self, &days, 1..=90, stored, window, cx));
            let capabilities = &config["environment"]["capabilities"];
            if flag(capabilities, "threadAutoSettlementScope") == Some(true) {
                let keep = setting(
                    Place::Server,
                    "sidebarAutoSettleKeepPullRequests",
                    copy::KEEP_PR,
                    copy::KEEP_PR_DESC,
                    json!(false),
                    None,
                );
                section = section.child(fields::switch(&keep, stored, cx));
            }
        }
        section
    }

    fn text_generation(
        &mut self,
        stored: &Stored,
        config: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let settings = &config["settings"];
        let is_automatic = flag(settings, "textGenerationModelSelectionExplicit") != Some(true)
            && settings["providerInstances"]
                .as_object()
                .is_some_and(|all| all.values().any(|it| it["inference"] == "local"));
        let model = setting(
            Place::Server,
            TEXT_MODEL,
            copy::TEXT_MODEL,
            if is_automatic {
                copy::TEXT_MODEL_AUTO_DESC
            } else {
                copy::TEXT_MODEL_DESC
            },
            default_text_model(),
            None,
        );
        let selection = stored.value(&model);
        let is_locked = stored.is_locked(Place::Server);
        let mut row = fields::row(&model, stored, cx);
        if selection != model.default && !is_locked {
            row = row.reset_action(reset_button(
                "reset-text-model",
                copy::RESET_TEXT_MODEL,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    let patch = json!({
                        TEXT_MODEL: default_text_model(),
                        "textGenerationModelSelectionExplicit": false,
                    });
                    fields::save_patch(patch, TEXT_MODEL, cx);
                }),
            ));
        }
        let row = row.control(
            ModelChoice {
                key: TEXT_MODEL,
                label: copy::TEXT_MODEL,
                config,
                selection: Some(selection),
                none: None,
                writes_text: true,
                is_locked,
                commit: |this: &mut Self, value, cx| {
                    fields::save(this, Place::Server, TEXT_MODEL, value, cx);
                },
            }
            .draw(self, window, cx),
        );
        let fallback = setting(
            Place::Server,
            "textGenerationFallback",
            copy::TEXT_FALLBACK,
            copy::FALLBACK_DESC,
            json!("local"),
            Some(copy::RESET_FALLBACK),
        );
        let titles = setting(
            Place::Server,
            "threadTitleInstructions",
            copy::TITLE_INSTRUCTIONS,
            copy::TITLE_INSTRUCTIONS_DESC,
            json!(""),
            Some(copy::RESET_TITLE_INSTRUCTIONS),
        );
        let mut streaming = setting(
            Place::Server,
            "responseStreamingMode",
            copy::RESPONSE_STREAMING,
            copy::STREAM_PARAGRAPH_DESC,
            json!("paragraph"),
            Some(copy::RESET_STREAMING),
        );
        if stored.value(&streaming) == "turn" {
            streaming.description = copy::STREAM_TURN_DESC.into();
        }
        let titles = fields::area(self, &titles, copy::TITLE_EXAMPLE, stored, window, cx);
        let streaming = fields::choice(
            &streaming,
            &[
                ("turn", copy::STREAM_TURN.into()),
                ("paragraph", copy::STREAM_PARAGRAPH.into()),
            ],
            stored,
            cx,
        );
        SettingsSection::new("text-generation", copy::SECTION_TEXT_GENERATION)
            .child(row)
            .child(fields::choice(
                &fallback,
                &[
                    ("local", copy::FALLBACK_LOCAL.into()),
                    ("any", copy::FALLBACK_ANY.into()),
                    ("none", copy::FALLBACK_NONE.into()),
                ],
                stored,
                cx,
            ))
            .child(self.advanced(
                vec![titles.into_any_element(), streaming.into_any_element()],
                cx,
            ))
    }

    /// Sends the snooze options after an edit; the draft stays until the server answers.
    fn send_snooze(&mut self, cx: &mut Context<Self>) {
        let patch = json!({ SNOOZE: self.snooze.sent() });
        super::connected::update_settings(cx, patch, |this: &mut Self, result, cx| {
            if let Err(error) = result {
                this.snooze.fail();
                this.tell(Notice::error(copy::NOT_SAVED, error));
            }
            cx.notify();
        });
        cx.notify();
    }

    fn edit_snooze(
        &mut self,
        key: u64,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut snooze::Row),
    ) {
        let before = self.snooze.presets();
        if let Some(row) = self.snooze.rows.iter_mut().find(|row| row.key == key) {
            edit(row);
        }
        if self.snooze.presets() != before {
            self.send_snooze(cx);
        }
        cx.notify();
    }

    fn snooze_rows(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let now = self.now();
        let options = setting(
            Place::Server,
            SNOOZE,
            copy::SNOOZE_OPTIONS,
            copy::SNOOZE_DESC,
            snooze::write(&DEFAULTS),
            None,
        );
        self.snooze.sync(snooze::read(&stored.value(&options)), now);
        let is_locked = stored.is_locked(Place::Server);
        let twelve_hour = text(&stored.device, "timestampFormat") != Some("24-hour");
        let presets = self.snooze.presets();
        let mut row = fields::row(&options, stored, cx);
        if !snooze::is_same(&presets, &DEFAULTS) && !is_locked {
            row = row.reset_action(reset_button(
                "reset-snooze",
                copy::RESET_SNOOZE,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.snooze.replace(&DEFAULTS, now);
                    this.send_snooze(cx);
                }),
            ));
        }
        let muted = Theme::installed(cx).colors.muted_foreground;
        let foreground = Theme::installed(cx).colors.foreground;
        let is_full = presets.len() >= MOST_PRESETS;
        let rows: Vec<Div> = self
            .snooze
            .rows
            .clone()
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let key = row.key;
                let shown = match snooze::preview(&presets, index, now, twelve_hour) {
                    Ok(wake) => div()
                        .flex()
                        .gap_2()
                        .child(div().text_color(foreground).child(wake.label))
                        .child(wake.when),
                    Err(reason) => div().child(reason),
                };
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.snooze_fields(row, is_locked, window, cx))
                    .child(
                        div()
                            .ml_auto()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(muted)
                            .child(shown)
                            .child(
                                IconButton::new(format!("snooze-remove-{key}"), IconName::Close)
                                    .label(copy::remove_snooze_option(index + 1))
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::IconSm)
                                    .disabled(is_locked)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.snooze.rows.retain(|row| row.key != key);
                                        this.send_snooze(cx);
                                    })),
                            ),
                    )
            })
            .collect();
        div().child(row).child(
            div()
                .id("snooze-list")
                .track_focus(&self.snooze_focus)
                .flex()
                .flex_col()
                .gap(px(6.))
                .px_4()
                .pb_3()
                .children(rows)
                .child(div().text_xs().text_color(muted).child(snooze::menu_line(
                    &presets,
                    now,
                    twelve_hour,
                )))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(
                            Button::new("snooze-add")
                                .label(copy::ADD_OPTION)
                                .icon(IconName::Plus)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .disabled(is_full || is_locked)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if this.snooze.add() {
                                        this.send_snooze(cx);
                                    }
                                })),
                        )
                        .children(is_full.then_some(copy::UP_TO_OPTIONS)),
                ),
        )
    }

    /// When an option wakes: after a duration, or on a day at a time.
    fn snooze_fields(
        &mut self,
        row: &snooze::Row,
        is_locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = row.key;
        let screen = cx.weak_entity();
        let day = match row.preset {
            Preset::After { .. } => "after",
            Preset::At { day, .. } => copy::DAYS[day].0,
        };
        let when = Choice::new(format!("snooze-when-{key}"), day)
            .option("after", copy::IN)
            .options(copy::DAYS)
            .disabled(is_locked)
            .aria_label(copy::WHEN)
            .on_pick(move |picked, _, cx| {
                let day = copy::DAYS
                    .iter()
                    .position(|(key, _)| *key == picked.as_ref());
                let _ = screen.update(cx, |this, cx| {
                    this.edit_snooze(key, cx, |row| row.set_when(day));
                });
            });
        let fields = div().flex().flex_wrap().items_center().gap_2().child(when);
        let Preset::At { time, .. } = row.preset else {
            return self.duration_fields(row, fields, is_locked, window, cx);
        };
        let id = format!("snooze-time-{key}");
        let field = TextField::new(snooze::time_text(time), "09:00");
        let state = self.form.text(id.clone(), field, window, cx, {
            let id = id.clone();
            move |this, typed, _, cx| match snooze::read_time(&typed) {
                Some(typed) => this.edit_snooze(key, cx, |row| {
                    if let Preset::At { time, .. } = &mut row.preset {
                        *time = typed;
                    }
                }),
                None => {
                    this.form.forget(&id);
                    cx.notify();
                }
            }
        });
        fields
            .child(div().text_xs().child(copy::AT))
            .child(row_input(id, state, copy::TIME, is_locked).w(px(96.)))
    }

    fn duration_fields(
        &mut self,
        row: &snooze::Row,
        fields: Div,
        is_locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = row.key;
        let (amount, unit) = row.amount();
        let id = format!("snooze-amount-{key}");
        let field = TextField::new(amount.to_string(), "");
        let state = self.form.text(id.clone(), field, window, cx, {
            let id = id.clone();
            move |this, typed, _, cx| {
                let mut kept = None;
                this.edit_snooze(key, cx, |row| {
                    let (amount, unit) = row.amount();
                    row.set_amount(typed.trim().parse().unwrap_or(amount), unit);
                    kept = Some(row.amount().0.to_string());
                });
                // Text that is no number, or one outside the range, gives way to the amount kept.
                if kept.as_deref() != Some(typed.trim()) {
                    this.form.forget(&id);
                }
            }
        });
        let step = |name: &str, label: &'static str, icon, by: i64| {
            IconButton::new(format!("snooze-{name}-{key}"), icon)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconSm)
                .disabled(is_locked)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.edit_snooze(key, cx, |row| {
                        let (amount, unit) = row.amount();
                        row.set_amount(amount + by, unit);
                    });
                }))
        };
        let screen = cx.weak_entity();
        fields
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(step("less", copy::DECREASE, IconName::Minus, -1))
                    .child(row_input(id, state, copy::AMOUNT, is_locked).w(px(64.)))
                    .child(step("more", copy::INCREASE, IconName::Plus, 1)),
            )
            .child(
                Choice::new(format!("snooze-unit-{key}"), UNITS[unit].0)
                    .options(
                        (0..UNITS.len())
                            .map(|unit| (UNITS[unit].0, snooze::unit_label(unit, amount))),
                    )
                    .disabled(is_locked)
                    .aria_label(copy::UNIT)
                    .on_pick(move |picked, _, cx| {
                        let unit = UNITS.iter().position(|(name, _)| *name == picked.as_ref());
                        let _ = screen.update(cx, |this, cx| {
                            this.edit_snooze(key, cx, |row| {
                                row.set_amount(row.amount().0, unit.unwrap_or_default());
                            });
                        });
                    }),
            )
    }
}

impl Render for ChatScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let stored = self.recorded.clone().unwrap_or_else(|| Stored::read(cx));
        let root = div()
            .relative()
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground);
        let mut page = SettingsPageContainer::new("chat-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let sections = match (self.panel, stored.config.clone()) {
            (Panel::Chat, _) => self.chat(&stored, cx),
            (Panel::Threads, Some(config)) => {
                if let Some(limited) = fields::limited_row(&stored) {
                    page = page.child(limited);
                }
                self.threads(&stored, &config, window, cx)
            }
            (Panel::Threads, None) => {
                return root.children(ServerState::read(cx).notice());
            }
        };
        if self.reveal_snooze && self.panel == Panel::Threads {
            // The snooze options are the third section, after any notices.
            let ix = page.len() + 2;
            self.reveal_snooze = false;
            cx.on_next_frame(window, move |this, _, cx| {
                if let Some(part) = this.parts.bounds_for_item(ix) {
                    let offset = this.scroll.offset();
                    let by = part.top() - this.scroll.bounds().top();
                    this.scroll.set_offset(point(offset.x, offset.y - by));
                    cx.notify();
                }
            });
        }
        let page = sections
            .into_iter()
            .fold(page, SettingsPageContainer::child)
            .measured(&self.parts);
        root.child(
            div()
                .id("settings-chat")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(page),
        )
    }
}

pub const SCREEN_ID: &str = "S10";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    let (key, panel) = if shell.route().pathname() == "/settings/threads" {
        ("S10-threads", Panel::Threads)
    } else {
        (SCREEN_ID, Panel::Chat)
    };
    let at_snooze = shell.route().hash() == "snooze-options";
    let key = if at_snooze { "S10-snooze" } else { key };
    shell.view("main", key, window, cx, move |window, cx| {
        let mut screen = ChatScreen::new(panel, window, cx);
        screen.reveal_snooze = at_snooze;
        screen
    })
}
