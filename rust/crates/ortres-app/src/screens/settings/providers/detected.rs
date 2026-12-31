//! "Detected on this machine": the harnesses the server found on its disk, to enable or connect.
//! Follows `DetectedHarnessesSection.tsx` and `DetectedHarnessesSection.logic.ts`.

use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::super::connected::{Notice, TextField, list, text};
use super::ProvidersScreen;
use super::rules::{self, Row};
use super::strings as copy;
use crate::live::{self, Live};
use crate::ui::badge::{Badge, BadgeSize, BadgeVariant};
use crate::ui::button::{Button, ButtonSize, ButtonVariant};
use crate::ui::input::{InputField, InputSize};
use crate::ui::loading::Spinner;
use crate::ui::settings::SettingsSection;

const ACP_REGISTRY: &str = "acpRegistry";
/// The device preference with the ids of the harnesses the person hid.
const HIDDEN: &str = "hiddenHarnesses";

/// What the last look at the disk answered.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Scan {
    Scanning,
    Done(Value),
    Failed(String),
}

/// The state of the section; `scan` stays empty until the page is first drawn.
#[derive(Default)]
pub(super) struct Detected {
    pub scan: Option<Scan>,
    /// Counts the scans, so that a late answer to an old one is dropped.
    asked: u64,
    show_hidden: bool,
    /// The harness whose executable is being typed.
    choosing: Option<String>,
}

/// Whether a connected or enabled harness still has its program.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Executable {
    Ok,
    Moved,
    Missing,
}

pub(super) fn executable_state(saved: Option<&str>, scanned: &[&str]) -> Executable {
    let found = if scanned.is_empty() {
        Executable::Missing
    } else {
        Executable::Ok
    };
    // A bare command relies on PATH, so it is fine while the scan found the harness.
    let Some(saved) = saved.filter(|path| path.contains(['/', '\\'])) else {
        return found;
    };
    let normalized = |path: &str| path.replace('\\', "/").to_lowercase();
    let saved = normalized(saved);
    if scanned.iter().any(|path| normalized(path) == saved) {
        Executable::Ok
    } else if scanned.is_empty() {
        Executable::Missing
    } else {
        Executable::Moved
    }
}

/// A driver's `binaryPath` or ACP's `commandPath`.
pub(super) fn saved_path(instance: &Value) -> Option<&str> {
    let config = instance.get("config")?;
    text(config, "binaryPath").or_else(|| text(config, "commandPath"))
}

/// `instance` enabled with `changes` laid over its config.
fn with_config(existing: Option<&Value>, driver: &str, changes: Map<String, Value>) -> Value {
    let mut next = existing.cloned().unwrap_or_else(|| json!({}));
    next["driver"] = json!(driver);
    next["enabled"] = json!(true);
    if !changes.is_empty() {
        let mut config = next
            .get("config")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        config.extend(changes);
        next["config"] = Value::Object(config);
    }
    next
}

/// The saved instance for an enabled harness: a binary path the person set wins.
pub(super) fn enabled_instance(
    existing: Option<&Value>,
    driver: &str,
    path: Option<&str>,
) -> Value {
    let has_path = existing
        .and_then(|it| it.get("config"))
        .and_then(|config| text(config, "binaryPath"))
        .is_some();
    let mut changes = Map::new();
    if let Some(path) = path.filter(|_| !has_path) {
        changes.insert("binaryPath".to_owned(), json!(path));
    }
    with_config(existing, driver, changes)
}

fn acp_instance(existing: Option<&Value>, harness: &Value) -> Value {
    let acp = &harness["acp"];
    let changes = Map::from_iter([
        ("source".to_owned(), json!("local")),
        ("agentId".to_owned(), json!("")),
        ("commandPath".to_owned(), acp["command"].clone()),
        ("commandArgs".to_owned(), acp["args"].clone()),
    ]);
    let mut next = with_config(existing, ACP_REGISTRY, changes);
    if text(&next, "displayName").is_none() {
        next["displayName"] = harness["name"].clone();
    }
    next
}

fn install_label(install: &Value) -> String {
    let kind = text(install, "kind").unwrap_or_default();
    let base = text(install, "host").unwrap_or(match kind {
        "cli" => "CLI",
        "vscode-extension" => "Extension",
        "desktop-app" => "Desktop app",
        _ => "Config folder",
    });
    if kind == "cli" {
        format!("CLI · {base}")
    } else {
        base.to_owned()
    }
}

/// The programs among the installs, which a provider can launch.
fn program_paths(harness: &Value) -> Vec<&str> {
    list(harness, "installs")
        .iter()
        .filter(|install| matches!(text(install, "kind"), Some("cli" | "desktop-app")))
        .filter_map(|install| text(install, "path"))
        .collect()
}

fn hidden(cx: &App) -> Vec<String> {
    let preferences = Live::get(cx).map(|live| live.preferences().values());
    preferences
        .map(|values| list(values, HIDDEN))
        .unwrap_or_default()
        .iter()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect()
}

fn muted_line(cx: &App, line: impl Into<SharedString>) -> Div {
    use gpui_kit::component::ActiveTheme as _;
    div()
        .text_xs()
        .line_height(px(16.))
        .text_color(cx.theme().muted_foreground)
        .child(line.into())
}

impl ProvidersScreen {
    /// Looks at the disk of the active server; `fresh` skips its short cache.
    pub(super) fn scan(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.detected.asked += 1;
        self.detected.scan = Some(Scan::Scanning);
        let asked = self.detected.asked;
        live::call(
            cx,
            "server.discoverHarnesses",
            json!({ "fresh": fresh }),
            move |this, result, cx| {
                if this.detected.asked != asked {
                    return;
                }
                this.detected.scan = Some(match result {
                    Ok(found) => Scan::Done(found),
                    Err(error) => Scan::Failed(error.to_string()),
                });
                cx.notify();
            },
        );
        cx.notify();
    }

    fn stored_instance(&self, id: &str) -> Option<Value> {
        self.settings()
            .get("providerInstances")
            .and_then(|instances| instances.get(id))
            .cloned()
    }

    /// Saves an instance from this section under the slot `id`.
    fn save_harness(&mut self, id: &str, next: Value, failure: String, cx: &mut Context<Self>) {
        let stored = self.stored_instance(id);
        let row = Row {
            id: id.to_owned(),
            driver: text(&next, "driver").unwrap_or_default().to_owned(),
            stored: stored.is_some(),
            instance: stored.unwrap_or(Value::Null),
            is_default: false,
        };
        self.save_titled(&row, next, failure.into(), cx);
    }

    fn set_hidden(&mut self, id: &str, hide: bool, cx: &mut Context<Self>) {
        let mut ids = hidden(cx);
        ids.retain(|it| it != id);
        if hide {
            ids.push(id.to_owned());
        }
        if let Err(error) = live::save_preferences(cx, &[(HIDDEN, json!(ids))]) {
            self.notice = Some(Notice::error(copy::NOT_SAVED, error));
        }
        cx.notify();
    }

    fn enable_harness(&mut self, harness: &Value, cx: &mut Context<Self>) {
        let (Some(driver), Some(name)) = (text(harness, "driver"), text(harness, "name")) else {
            return;
        };
        // A binary found in an extension or desktop app is not on PATH, so pin it.
        let path = program_paths(harness).first().copied();
        let next = enabled_instance(self.stored_instance(driver).as_ref(), driver, path);
        self.save_harness(driver, next, format!("Could not enable {name}"), cx);
        self.select(driver.to_owned(), cx);
    }

    fn connect_harness(&mut self, harness: &Value, cx: &mut Context<Self>) {
        let (Some(id), Some(name)) = (text(harness, "id"), text(harness, "name")) else {
            return;
        };
        let next = acp_instance(self.stored_instance(id).as_ref(), harness);
        self.save_harness(id, next, format!("Could not connect {name}"), cx);
        self.select(id.to_owned(), cx);
    }

    /// The path typed for a harness becomes what its instance launches.
    fn choose_executable(&mut self, harness: &Value, cx: &mut Context<Self>) {
        let (Some(id), Some(name)) = (text(harness, "id"), text(harness, "name")) else {
            return;
        };
        let typed = self.form.value(&format!("harness-{id}"), cx);
        let path = typed.trim();
        if path.is_empty() {
            return;
        }
        let failure = format!("Could not update {name}");
        match text(harness, "driver") {
            Some(driver) => {
                let changes = Map::from_iter([("binaryPath".to_owned(), json!(path))]);
                let next = with_config(self.stored_instance(driver).as_ref(), driver, changes);
                self.save_harness(driver, next, failure, cx);
            }
            None => {
                let Some(stored) = self.stored_instance(id) else {
                    return;
                };
                let changes = Map::from_iter([("commandPath".to_owned(), json!(path))]);
                let next = with_config(Some(&stored), ACP_REGISTRY, changes);
                self.save_harness(id, next, failure, cx);
            }
        }
        self.detected.choosing = None;
        self.form.forget(&format!("harness-{id}"));
        cx.notify();
    }

    fn harness_row(
        &mut self,
        harness: &Value,
        is_hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = text(harness, "id").unwrap_or_default().to_owned();
        let name = text(harness, "name").unwrap_or_default().to_owned();
        let driver = text(harness, "driver");
        let slot = driver.unwrap_or(&id).to_owned();
        let instance = self.stored_instance(&slot);
        let linked = instance.as_ref().is_some_and(|it| {
            rules::enabled(it) && (driver.is_some() || text(it, "driver") == Some(ACP_REGISTRY))
        });
        let paths = program_paths(harness);
        let can_enable = !paths.is_empty();
        let mut scanned = paths.clone();
        scanned.extend(harness.get("acp").and_then(|acp| text(acp, "command")));
        let state = executable_state(instance.as_ref().and_then(saved_path), &scanned);
        let manage = self.can_manage;
        let button = |key: &str, label: &'static str, variant| {
            Button::new(format!("harness-{key}-{id}"))
                .label(label)
                .variant(variant)
                .size(ButtonSize::Xs)
        };
        let choose = |this: &mut Self, id: &str, cx: &mut Context<Self>| {
            let open = this.detected.choosing.as_deref() == Some(id);
            this.detected.choosing = (!open).then(|| id.to_owned());
            cx.notify();
        };

        let mut details = div().flex_1().min_w_0().flex().flex_col().child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_2()
                .child(
                    div()
                        .text_sm()
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(name.clone()),
                )
                .children(text(harness, "version").map(|it| muted_line(cx, it.to_owned()))),
        );
        details =
            details
                .children(text(harness, "vendor").map(|it| muted_line(cx, it.to_owned())))
                .child(
                    div().mt_1p5().flex().flex_wrap().gap_1().children(
                        list(harness, "installs").iter().take(4).enumerate().map(
                            |(at, install)| {
                                Badge::new(format!("install-{id}-{at}"), install_label(install))
                                    .variant(BadgeVariant::Outline)
                                    .size(BadgeSize::Sm)
                            },
                        ),
                    ),
                );
        if linked && state != Executable::Ok {
            let warning = if state == Executable::Moved {
                copy::SAVED_PROGRAM_MOVED
            } else {
                copy::NOT_FOUND_HERE
            };
            let fix = if state == Executable::Moved {
                let harness = harness.clone();
                let (slot, instance) = (slot.clone(), instance.clone());
                let found = paths.first().map(|path| (*path).to_owned());
                button("path", copy::UPDATE_PATH, ButtonVariant::Outline)
                    .disabled(!manage)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let Some(driver) = text(&harness, "driver") else {
                            return this.connect_harness(&harness, cx);
                        };
                        let Some(path) = &found else { return };
                        let changes = Map::from_iter([("binaryPath".to_owned(), json!(path))]);
                        let next = with_config(instance.as_ref(), driver, changes);
                        let name = text(&harness, "name").unwrap_or_default();
                        this.save_harness(&slot, next, format!("Could not update {name}"), cx);
                    }))
            } else {
                let id = id.clone();
                button("choose", copy::CHOOSE_EXECUTABLE, ButtonVariant::Outline)
                    .disabled(!manage)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| choose(this, &id, cx)))
            };
            let off = {
                let (slot, instance, name) = (slot.clone(), instance.clone(), name.clone());
                button("disable", copy::DISABLE, ButtonVariant::GhostMuted)
                    .disabled(!manage)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let Some(mut next) = instance.clone() else {
                            return;
                        };
                        next["enabled"] = json!(false);
                        this.save_harness(&slot, next, format!("Could not update {name}"), cx);
                    }))
            };
            details = details.child(
                div()
                    .mt_2()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Badge::new(format!("harness-state-{id}"), warning)
                            .variant(BadgeVariant::Warning)
                            .size(BadgeSize::Sm),
                    )
                    .child(fix)
                    .child(off),
            );
        }
        if driver.is_some() && !linked && !can_enable {
            details = details.child(muted_line(cx, copy::ONLY_SETTINGS_FOUND).mt_1p5());
        }
        if self.detected.choosing.as_deref() == Some(id.as_str()) {
            let target = harness.clone();
            let field = self.form.draft(
                format!("harness-{id}"),
                TextField::new("", copy::EXECUTABLE_PLACEHOLDER),
                window,
                cx,
                move |this, _, cx| this.choose_executable(&target, cx),
            );
            let empty = self
                .form
                .value(&format!("harness-{id}"), cx)
                .trim()
                .is_empty();
            let target = harness.clone();
            details = details.child(
                div()
                    .mt_2()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div().flex_1().min_w_0().child(
                            InputField::new(format!("harness-path-{id}"), field)
                                .size(InputSize::Sm)
                                .aria_label(format!("Path to {name}'s executable")),
                        ),
                    )
                    .child(
                        button("save", copy::SAVE, ButtonVariant::Default)
                            .disabled(empty)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.choose_executable(&target, cx);
                            })),
                    ),
            );
        }

        let mut actions = div().flex().flex_none().items_center().gap_1p5().pt(px(2.));
        let badge = |label: &'static str| {
            Badge::new(format!("harness-linked-{id}"), label)
                .variant(BadgeVariant::Success)
                .size(BadgeSize::Sm)
        };
        actions = if linked {
            let label = if driver.is_some() {
                copy::ENABLED
            } else {
                copy::CONNECTED
            };
            actions.children((state == Executable::Ok).then(|| badge(label)))
        } else if driver.is_some() && can_enable {
            let harness = harness.clone();
            actions.child(
                button("enable", copy::ENABLE, ButtonVariant::Outline)
                    .disabled(!manage)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.enable_harness(&harness, cx);
                    })),
            )
        } else if driver.is_some() {
            let (open, toggled) = (id.clone(), id.clone());
            actions
                .child(
                    button("choose", copy::CHOOSE_EXECUTABLE, ButtonVariant::Outline)
                        .disabled(!manage)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            choose(this, &open, cx);
                        })),
                )
                .child(
                    button("hide", copy::HIDE, ButtonVariant::GhostMuted).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.set_hidden(&toggled, !is_hidden, cx);
                        },
                    )),
                )
        } else if harness.get("acp").is_some() {
            let harness = harness.clone();
            let allowed = manage && rules::driver_allowed(self.config(), ACP_REGISTRY);
            actions.child(
                button("connect", copy::CONNECT_ACP, ButtonVariant::Outline)
                    .disabled(!allowed)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.connect_harness(&harness, cx);
                    })),
            )
        } else {
            actions.child(muted_line(cx, copy::NO_ADAPTER))
        };
        div()
            .flex()
            .items_start()
            .gap_3()
            .px_4()
            .py_3()
            .child(details)
            .child(actions)
    }

    pub(super) fn detected_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        use gpui_kit::component::ActiveTheme as _;
        let scan = self.detected.scan.clone().unwrap_or(Scan::Scanning);
        let scanning = scan == Scan::Scanning;
        let rescan = Button::new("harness-rescan")
            .icon(IconName::RefreshCw)
            .label(copy::RESCAN)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Xs)
            .disabled(scanning)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.scan(true, cx)));
        let section =
            SettingsSection::new("detected-harnesses", copy::DETECTED).header_action(rescan);
        let line = || {
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_4()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
        };
        let found = match scan {
            Scan::Scanning => {
                let spinner = Spinner::new("harness-scanning");
                return section.child(line().child(spinner).child(copy::LOOKING));
            }
            Scan::Failed(message) => {
                let text = format!("Could not scan this machine: {message}");
                return section.child(line().child(text));
            }
            Scan::Done(found) => found,
        };
        let ids = hidden(cx);
        let all = list(&found, "harnesses");
        let is_hidden =
            |harness: &Value| text(harness, "id").is_some_and(|id| ids.iter().any(|it| it == id));
        let hidden_count = all.iter().filter(|it| is_hidden(it)).count();
        let shown: Vec<&Value> = all
            .iter()
            .filter(|it| self.detected.show_hidden || !is_hidden(it))
            .collect();
        if shown.is_empty() {
            return section.child(line().child(copy::NOTHING_DETECTED));
        }
        let border = cx.theme().border.opacity(0.5);
        let mut rows = div().flex().flex_col();
        for harness in shown {
            let hidden = is_hidden(harness);
            rows = rows.child(self.harness_row(harness, hidden, window, cx));
        }
        if hidden_count > 0 {
            let label = if self.detected.show_hidden {
                copy::HIDE_HIDDEN.to_owned()
            } else {
                format!("Show hidden ({hidden_count})")
            };
            rows = rows.child(
                div()
                    .flex()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("harness-show-hidden")
                            .label(label)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.detected.show_hidden = !this.detected.show_hidden;
                                cx.notify();
                            })),
                    ),
            );
        }
        if !list(&found, "scannedRoots").is_empty() {
            rows = rows.child(
                muted_line(cx, copy::SCANNED)
                    .text_size(px(11.))
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(border),
            );
        }
        section.child(rows)
    }
}
