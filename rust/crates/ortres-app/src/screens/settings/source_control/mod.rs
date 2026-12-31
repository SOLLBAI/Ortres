//! Settings → Source control (S24): `SourceControlSettings.tsx` and the sections beside it.

mod hosts;
mod rules;
mod strings;
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
mod trackers;
mod writing;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{Form, Notice, ServerState, flag, list, text};
use super::fields::{self, Page, Place, Setting, Stored};
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, BrandIcon, Button, ButtonSize, ButtonVariant, Choice, Empty,
    EmptyMediaVariant, IconButton, SettingsPageContainer, SettingsSection, Skeleton, SkeletonShape,
    Switch,
};

use hosts::SignIn;
use rules::{Dot, Summary};
use strings as copy;

/// The server's answer to one question of the page, which stays drawn while it is asked again.
#[derive(Default)]
struct Asked {
    answer: Option<Value>,
    is_pending: bool,
    error: Option<String>,
}

pub struct SourceControlScreen {
    recorded: Option<Stored>,
    form: Form,
    notice: Option<Notice>,
    discovery: Asked,
    trackers: Asked,
    /// The projects of the server: id and title.
    projects: Vec<(String, String)>,
    /// The rows that show their details.
    open: HashSet<String>,
    /// The hosts whose accounts are readable.
    revealed: HashSet<String>,
    /// The hosts and trackers with a change under way.
    saving: HashSet<String>,
    sign_ins: HashMap<String, SignIn>,
    tracker_errors: HashMap<String, String>,
    adding_account: HashSet<String>,
    is_advanced_open: bool,
    scroll: ScrollHandle,
    _live: Subscription,
    _window: Subscription,
}

impl Page for SourceControlScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }
    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

fn projects(cx: &App) -> Vec<(String, String)> {
    let shell = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.shell(Some(LOCAL_ENVIRONMENT)).ok());
    let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
    let projects = snapshot.map_or(&[][..], |snapshot| snapshot.projects.as_slice());
    projects
        .iter()
        .filter(|project| flag(project.value(), "isScratch") != Some(true))
        .filter_map(|project| Some((project.str("id")?, project.str("title")?)))
        .map(|(id, title)| (id.to_owned(), title.to_owned()))
        .collect()
}

impl SourceControlScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            recorded: None,
            form: Form::default(),
            notice: None,
            discovery: Asked::default(),
            trackers: Asked::default(),
            projects: Vec::new(),
            open: HashSet::new(),
            revealed: HashSet::new(),
            saving: HashSet::new(),
            sign_ins: HashMap::new(),
            tracker_errors: HashMap::new(),
            adding_account: HashSet::new(),
            is_advanced_open: false,
            scroll: ScrollHandle::new(),
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
            // A login made in a terminal changes nothing the app can read, so coming back to the
            // window asks again.
            _window: cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && this.discovery.answer.is_some() {
                    this.scan(cx);
                }
            }),
        };
        this.sync(cx);
        this
    }

    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let answer = |value: Value| Asked {
            answer: Some(value),
            ..Asked::default()
        };
        Self {
            discovery: answer(recorded["discovery"].take()),
            trackers: answer(recorded["trackers"].take()),
            projects: vec![("project-one".to_owned(), "Example app".to_owned())],
            open: ["github".to_owned(), "linear/".to_owned()].into(),
            recorded: Some(Stored {
                device: Value::Null,
                config: Some(Arc::new(recorded["config"].take())),
                can_write: true,
            }),
            ..Self::new(window, cx)
        }
    }

    /// The recorded page scrolled down, for a picture of its lower parts.
    pub fn recorded_at(top: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::recorded(window, cx);
        this.is_advanced_open = true;
        this.scroll.set_offset(point(px(0.), px(-top)));
        this
    }

    fn stored(&self, cx: &App) -> Stored {
        self.recorded.clone().unwrap_or_else(|| Stored::read(cx))
    }

    fn settings(&self, cx: &App) -> Value {
        self.stored(cx)
            .config
            .map(|config| config["settings"].clone())
            .unwrap_or_default()
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.recorded.is_some() {
            return;
        }
        if super::connected::ready_config(cx).is_none() {
            self.discovery = Asked::default();
            self.trackers = Asked::default();
            self.sign_ins.clear();
            self.saving.clear();
            return;
        }
        self.projects = projects(cx);
        if self.discovery.answer.is_none() && self.discovery.error.is_none() {
            self.scan(cx);
        }
        let trackers = &self.trackers;
        if trackers.answer.is_none() && trackers.error.is_none() && !trackers.is_pending {
            self.load_trackers(cx);
        }
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        if self.discovery.is_pending || self.recorded.is_some() {
            return;
        }
        self.discovery.is_pending = true;
        live::call(
            cx,
            "server.discoverSourceControl",
            json!({}),
            |this: &mut Self, result, cx| {
                this.discovery.is_pending = false;
                match result {
                    Ok(answer) => {
                        this.discovery.answer = Some(answer);
                        this.discovery.error = None;
                    }
                    Err(error) => this.discovery.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn defaults(&self, stored: &Stored, cx: &mut Context<Self>) -> SettingsSection {
        let switched = |key, title, about: &'static str, reset| Setting {
            key,
            title,
            description: about.into(),
            place: Place::Server,
            default: json!(false),
            reset: Some(reset),
        };
        let pull = switched(
            "defaultAutoPull",
            copy::AUTO_PULL,
            copy::AUTO_PULL_ABOUT,
            copy::RESET_AUTO_PULL,
        );
        let credits = switched(
            "removeAgentCreditsOnMerge",
            copy::AGENT_CREDITS,
            copy::AGENT_CREDITS_ABOUT,
            copy::RESET_AGENT_CREDITS,
        );
        let method = Setting {
            key: "pullRequestMergeMethod",
            title: copy::MERGE_METHOD,
            description: copy::MERGE_METHOD_ABOUT.into(),
            place: Place::Server,
            default: Value::Null,
            reset: Some(copy::RESET_MERGE_METHOD),
        };
        let screen = cx.weak_entity();
        let value = stored.value(&method);
        let methods = Choice::new("merge-method", value.as_str().unwrap_or("last").to_owned())
            .options(copy::MERGE_METHODS)
            .disabled(stored.is_locked(Place::Server))
            .aria_label(copy::MERGE_METHOD)
            .on_pick(move |value, _, cx| {
                let value = match value.as_ref() {
                    "last" => Value::Null,
                    method => json!(method),
                };
                let _ = screen.update(cx, |this, cx| {
                    fields::save(this, Place::Server, "pullRequestMergeMethod", value, cx);
                });
            });
        SettingsSection::new("source-control-defaults", copy::REPOSITORIES)
            .child(fields::switch(&pull, stored, cx))
            .child(fields::switch(&credits, stored, cx))
            .child(fields::row(&method, stored, cx).control(methods))
    }

    fn scan_button(&self, cx: &mut Context<Self>) -> IconButton {
        IconButton::new("rescan", IconName::RefreshCw)
            .label(copy::RESCAN)
            .tooltip(copy::RESCAN_TOOLTIP)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .loading(self.discovery.is_pending)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.scan(cx)))
    }

    fn environment(
        &mut self,
        stored: &Stored,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingsSection> {
        let answer = self.discovery.answer.clone();
        if answer.is_none() && self.discovery.error.is_none() {
            return vec![
                skeleton("vcs-skeleton", copy::VERSION_CONTROL).header_action(self.scan_button(cx)),
                skeleton("providers-skeleton", copy::PROVIDERS),
            ];
        }
        let answer = answer.unwrap_or_default();
        let systems = list(&answer, "versionControlSystems");
        let providers = list(&answer, "sourceControlProviders");
        if systems.is_empty() && providers.is_empty() {
            return vec![self.nothing_found(cx)];
        }
        let theme = Theme::installed(cx).clone();
        let mut sections = Vec::new();
        if !systems.is_empty() {
            let mut section = SettingsSection::new("version-control", copy::VERSION_CONTROL)
                .header_action(self.scan_button(cx));
            for item in systems {
                section = section.child(self.tool_row(item, &theme, cx));
            }
            sections.push(section);
        }
        if !providers.is_empty() {
            let mut section = SettingsSection::new("source-control-providers", copy::PROVIDERS);
            if systems.is_empty() {
                section = section.header_action(self.scan_button(cx));
            }
            for item in providers {
                section = section.child(self.provider_row(item, stored, &theme, window, cx));
            }
            sections.push(section);
        }
        sections
    }

    fn nothing_found(&self, cx: &mut Context<Self>) -> SettingsSection {
        let (title, about) = match &self.discovery.error {
            Some(error) => (copy::SCAN_FAILED, error.clone()),
            None => (copy::NOTHING_DETECTED, copy::INSTALL_GIT.to_owned()),
        };
        SettingsSection::new("source-control", copy::SERVER_ENVIRONMENT).child(
            Empty::new("nothing-detected")
                .icon(IconName::GitPullRequest, EmptyMediaVariant::Icon)
                .title(title)
                .description(about)
                .action(
                    Button::new("scan")
                        .label(copy::SCAN)
                        .icon(IconName::RefreshCw)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .loading(self.discovery.is_pending)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.scan(cx))),
                ),
        )
    }

    /// The name, version and state of a tool or a host.
    fn about(&self, item: &Value, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let kind = text(item, "kind").unwrap_or_default().to_owned();
        let is_signed_out = text(&item["auth"], "status") == Some("unauthenticated");
        let badge = if rules::is_not_ready(item) {
            Some((copy::COMING_SOON, BadgeVariant::Warning))
        } else {
            is_signed_out.then_some((copy::NOT_AUTHENTICATED, BadgeVariant::Secondary))
        };
        let icon = if item.get("auth").is_some() {
            IconName::GitPullRequest
        } else {
            IconName::GitBranch
        };
        let line = match rules::summary(item) {
            Summary::Text(summary) => div().child(summary),
            Summary::SignedIn { account, detail } => {
                let line = div().flex().flex_wrap().items_center().gap_1();
                let line = match account {
                    Some(account) => line.child(copy::AUTHENTICATED_AS).child(self.account(
                        format!("account:{kind}"),
                        &account,
                        cx,
                    )),
                    None => line.child("Authenticated"),
                };
                line.children(detail.map(|detail| format!("· {detail}")))
            }
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                name_line(
                    &kind,
                    icon,
                    rules::dot(item),
                    text(item, "label").unwrap_or_default(),
                    theme,
                )
                .children(
                    rules::some(item, "version").map(|version| {
                        code(version, theme).text_color(theme.colors.muted_foreground)
                    }),
                )
                .children(badge.map(|(label, variant)| {
                    Badge::new(format!("state-{kind}"), label)
                        .variant(variant)
                        .size(BadgeSize::Sm)
                })),
            )
            .child(small(theme).child(line))
    }

    /// An account name that is hidden until it is clicked.
    fn account(&self, id: String, account: &str, cx: &mut Context<Self>) -> Button {
        let is_open = self.revealed.contains(&id);
        Button::new(id.clone())
            .label(login(account, is_open))
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Micro)
            .aria_label(if is_open {
                copy::HIDE_ACCOUNT
            } else {
                copy::REVEAL_ACCOUNT
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.flip_reveal(&id);
                cx.notify();
            }))
    }

    fn flip_reveal(&mut self, key: &str) {
        if !self.revealed.remove(key) {
            self.revealed.insert(key.to_owned());
        }
    }

    fn tool_row(&self, item: &Value, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let label = text(item, "label").unwrap_or_default();
        let is_not_ready = rules::is_not_ready(item);
        let availability = (!is_not_ready).then(|| {
            Switch::new(format!("available-{label}"))
                .checked(text(item, "status") == Some("available"))
                .disabled(true)
                .aria_label(format!("{label} availability"))
        });
        item_row()
            .when(is_not_ready, |row| row.opacity(0.8))
            .child(self.about(item, theme, cx))
            .children(availability)
    }

    fn provider_row(
        &mut self,
        item: &Value,
        stored: &Stored,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = text(item, "kind").unwrap_or_default().to_owned();
        let label = text(item, "label").unwrap_or_default().to_owned();
        let settings = stored.config.as_ref().map(|config| &config["settings"]);
        let is_offered = rules::is_offered(settings.unwrap_or(&Value::Null), &kind);
        let setup = rules::setup(&kind);
        let is_open = setup.is_some() && self.open.contains(&kind);
        let toggle = setup
            .is_some()
            .then(|| self.details_button(&kind, &label, is_open, cx));
        let screen = cx.weak_entity();
        let offered_kind = kind.clone();
        let offer = Switch::new(format!("offer-{kind}"))
            .checked(is_offered)
            .disabled(stored.is_locked(Place::Server))
            .tooltip(copy::OFFER_TOOLTIP)
            .aria_label(copy::offer(&label))
            .on_change(move |checked, _, cx| {
                let patch = json!({ "offeredSourceControlProviders": { &offered_kind: checked } });
                let _ = screen.update(cx, |_, cx| {
                    fields::save_patch::<Self>(patch, "offeredSourceControlProviders", cx);
                });
            });
        let row = item_row()
            .child(self.about(item, theme, cx))
            .child(controls().children(toggle).child(offer));
        let details = setup
            .filter(|_| is_open)
            .map(|setup| self.host_details(setup, item, stored, theme, window, cx));
        div()
            .child(row)
            .children(details.map(|details| div().px_4().pt_1().pb_4().child(details)))
    }

    fn details_button(
        &self,
        id: &str,
        label: &str,
        is_open: bool,
        cx: &mut Context<Self>,
    ) -> IconButton {
        let key = id.to_owned();
        let icon = if is_open {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        };
        IconButton::new(format!("details-{id}"), icon)
            .label(copy::toggle_details(label))
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if !this.open.remove(&key) {
                    this.open.insert(key.clone());
                }
                cx.notify();
            }))
    }
}

/// An account name, or a mark in its place that does not tell its length.
fn login(account: &str, is_open: bool) -> String {
    let shown = if is_open {
        account
    } else {
        copy::HIDDEN_ACCOUNT
    };
    shown.to_owned()
}

fn link(id: impl Into<SharedString>, label: &'static str, url: String) -> Button {
    Button::new(id)
        .label(label)
        .icon(IconName::ExternalLink)
        .variant(ButtonVariant::Link)
        .size(ButtonSize::Micro)
        .on_click(move |_, _, cx| cx.open_url(&url))
}

fn item_row() -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_4()
        .py_3()
}

fn controls() -> Div {
    div().flex().flex_none().items_center().gap_2()
}

fn small(theme: &Theme) -> Div {
    div()
        .text_xs()
        .text_color(theme.colors.muted_foreground.opacity(0.8))
}

fn code(text: &str, theme: &Theme) -> Div {
    div()
        .text_xs()
        .font_family(theme.typography.code_font_family.clone())
        .child(text.to_owned())
}

/// The icon of a tool, a host or a tracker with its state, and the name after it.
fn name_line(kind: &str, icon: IconName, dot: Dot, name: &str, theme: &Theme) -> Div {
    let color = match dot {
        Dot::Good => theme.colors.success,
        Dot::Missing => theme.colors.warning,
        Dot::Muted => theme.colors.muted_foreground.opacity(0.35),
    };
    let mark = div()
        .relative()
        .size_5()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .text_color(theme.colors.foreground.opacity(0.8))
        .child(match BrandIcon::of(kind) {
            Some(brand) => brand.size(px(18.)).into_any_element(),
            None => Icon::new(icon).size(px(18.)).into_any_element(),
        })
        .child(
            div()
                .absolute()
                .top(px(-3.))
                .left(px(-3.))
                .size(px(10.))
                .rounded_full()
                .border_2()
                .border_color(theme.colors.card)
                .bg(color),
        );
    div()
        .flex()
        .flex_wrap()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(mark)
        .child(
            div()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(name.to_owned()),
        )
}

fn skeleton(id: &'static str, title: &'static str) -> SettingsSection {
    let pill = |part: &str, row: usize, width: f32, height: f32| {
        Skeleton::new(format!("{id}-{part}-{row}"))
            .shape(SkeletonShape::Pill)
            .size(px(width), px(height))
    };
    let mut section = SettingsSection::new(id, title);
    for row in 0..2 {
        section = section.child(
            item_row()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(pill("name", row, 160., 16.))
                        .child(pill("about", row, 320., 12.)),
                )
                .child(pill("switch", row, 36., 20.)),
        );
    }
    section
}

impl Render for SourceControlScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stored = self.stored(cx);
        let theme = Theme::installed(cx).clone();
        let root = div()
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground);
        if self.recorded.is_none()
            && let Some(notice) = ServerState::read(cx).notice()
        {
            return root.child(notice);
        }
        let mut page = SettingsPageContainer::new("source-control-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        if let Some(limited) = fields::limited_row(&stored) {
            page = page.child(limited);
        }
        page = page.child(self.defaults(&stored, cx));
        for section in self.environment(&stored, window, cx) {
            page = page.child(section);
        }
        if let Some(trackers) = self.tracker_section(&stored, &theme, window, cx) {
            page = page.child(trackers);
        }
        page = page.child(self.writing_section(&stored, window, cx));
        root.child(
            div()
                .id("settings-source-control")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(page),
        )
    }
}

pub const SCREEN_ID: &str = "S24";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, SourceControlScreen::new)
}
