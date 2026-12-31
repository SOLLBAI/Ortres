//! Settings → Archive (S8): `ArchivedThreadsPanel.tsx`.

mod rules;
mod strings;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::thread_commands::uuid_v4;
use serde_json::{Value, json};

use super::connected::{Notice, ServerState};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{
    AlertDialog, ButtonSize, ButtonVariant, IconButton, SettingsPageContainer, SettingsRow,
    SettingsSection, Spinner, SpinnerSize, SpinnerTone,
};

use rules::{Group, Page, Thread, filterable, groups, hidden_tags};
use strings as copy;
pub use strings::ago;

/// Every row has this height, so the ones out of sight need not be drawn to know their place.
const ROW_HEIGHT: f32 = 67.;
/// A title, the gap below it and the gap to the next group.
const TITLE_HEIGHT: f32 = 70.;
const OVERSCAN: f32 = 600.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Unarchive,
    Delete,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Unarchive => copy::UNARCHIVE,
            Self::Delete => copy::DELETE,
        }
    }

    fn command(self) -> &'static str {
        match self {
            Self::Unarchive => "thread.unarchive",
            Self::Delete => "thread.delete",
        }
    }

    fn failure(self) -> &'static str {
        match self {
            Self::Unarchive => copy::UNARCHIVE_FAILED,
            Self::Delete => copy::DELETE_FAILED,
        }
    }
}

enum Answer {
    Loading,
    Loaded(Value),
    Failed,
}

/// The settings of the tag filter, for each environment.
type Filters = Vec<(String, Option<Vec<String>>)>;

pub struct ArchivedScreen {
    is_recorded: bool,
    now: i64,
    answers: BTreeMap<String, Answer>,
    filters: Filters,
    groups: Vec<Group>,
    pending: HashSet<(String, String)>,
    asked: Option<Thread>,
    notice: Option<Notice>,
    scroll: ScrollHandle,
    _live: Subscription,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// The connections that answer now.
fn connected(cx: &App) -> Vec<Arc<crate::data::Environment>> {
    let data = Live::get(cx).and_then(Live::data);
    let mut environments = data.map(|data| data.environments()).unwrap_or_default();
    environments.retain(|it| it.status() == ConnectionStatus::Connected);
    environments
}

impl ArchivedScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            is_recorded: false,
            now: now(),
            answers: BTreeMap::new(),
            filters: Vec::new(),
            groups: Vec::new(),
            pending: HashSet::new(),
            asked: None,
            notice: None,
            scroll: ScrollHandle::new(),
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        };
        this.sync(cx);
        this
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let pages: Vec<Page> = recorded["environments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|it| Page {
                key: it["key"].as_str().unwrap_or_default(),
                label: it["label"].as_str().unwrap_or_default(),
                snapshot: Some(&it["snapshot"]),
                hidden_tags: None,
                live: Vec::new(),
            })
            .collect();
        Self {
            is_recorded: true,
            now: recorded["now"].as_i64().unwrap_or_default(),
            groups: groups(&pages),
            ..Self::new(cx)
        }
    }

    /// Asks each environment once after it connects.
    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.is_recorded {
            return;
        }
        let environments = connected(cx);
        let count = self.answers.len();
        self.answers
            .retain(|key, _| environments.iter().any(|it| it.id() == key));
        let filters: Filters = environments
            .iter()
            .map(|it| {
                let config = it.server_config();
                let tags = config.and_then(|config| hidden_tags(&config["settings"]));
                (it.id().to_owned(), tags)
            })
            .collect();
        for environment in &environments {
            if !self.answers.contains_key(environment.id()) {
                self.load(environment.id().to_owned(), cx);
            }
        }
        if count != self.answers.len() || filters != self.filters {
            self.filters = filters;
            self.regroup(cx);
        }
    }

    fn load(&mut self, key: String, cx: &mut Context<Self>) {
        self.answers.entry(key.clone()).or_insert(Answer::Loading);
        let environment = key.clone();
        live::run(
            cx,
            move |data| async move {
                let method = "orchestration.getArchivedShellSnapshot";
                data.call(Some(&environment), method, json!({})).await
            },
            move |this: &mut Self, result, cx| {
                let answer = result.map_or(Answer::Failed, Answer::Loaded);
                this.answers.insert(key, answer);
                this.regroup(cx);
            },
        );
    }

    fn regroup(&mut self, cx: &mut Context<Self>) {
        let environments = connected(cx);
        let named: Vec<(String, Vec<_>)> = environments
            .iter()
            .map(|it| {
                let config = it.server_config();
                let label = config
                    .as_ref()
                    .and_then(|config| config["environment"]["label"].as_str())
                    .unwrap_or(it.id());
                let shell = it.shell();
                let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
                let threads = snapshot.map_or(&[][..], |snapshot| snapshot.threads.as_slice());
                let live = threads.iter().map(|row| filterable(row.value()));
                (label.to_owned(), live.collect())
            })
            .collect();
        let pages: Vec<Page> = environments
            .iter()
            .zip(&named)
            .map(|(it, (label, live))| Page {
                key: it.id(),
                label,
                snapshot: match self.answers.get(it.id()) {
                    Some(Answer::Loaded(snapshot)) => Some(snapshot),
                    _ => None,
                },
                hidden_tags: it
                    .server_config()
                    .and_then(|config| hidden_tags(&config["settings"])),
                live: live.clone(),
            })
            .collect();
        self.groups = groups(&pages);
        self.now = now();
        cx.notify();
    }

    fn ask(&mut self, action: Action, thread: &Thread, cx: &mut Context<Self>) {
        let is_asked = action == Action::Delete
            && Live::get(cx)
                .is_none_or(|live| live.preferences().values()["confirmThreadDelete"] != false);
        if is_asked {
            self.asked = Some(thread.clone());
            cx.notify();
        } else {
            self.act(action, thread, cx);
        }
    }

    fn act(&mut self, action: Action, thread: &Thread, cx: &mut Context<Self>) {
        let pending = (thread.key.clone(), thread.id.clone());
        let Ok(command) = uuid_v4() else {
            return;
        };
        if !self.pending.insert(pending.clone()) {
            return;
        }
        cx.notify();
        let payload = json!({
            "type": action.command(),
            "commandId": command,
            "threadId": thread.id,
        });
        let key = thread.key.clone();
        live::run(
            cx,
            move |data| async move {
                data.call(Some(&key), "orchestration.dispatchCommand", payload)
                    .await
            },
            move |this: &mut Self, result, cx| {
                this.pending.remove(&pending);
                match result {
                    Ok(_) => this.load(pending.0, cx),
                    Err(error) => this.notice = Some(Notice::error(action.failure(), error)),
                }
                cx.notify();
            },
        );
    }

    fn row(&self, thread: &Thread, is_first: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let elapsed = |at: i64| copy::ago(self.now - at);
        let environment = thread.environment.as_ref();
        let description = format!(
            "{}Archived {} · Created {}",
            environment.map_or(String::new(), |it| format!("{it} · ")),
            elapsed(thread.archived_at),
            elapsed(thread.created_at)
        );
        let id = format!("{}:{}", thread.key, thread.id);
        let is_pending = self
            .pending
            .contains(&(thread.key.clone(), thread.id.clone()));
        let button = |action: Action, icon: IconName, variant: ButtonVariant| {
            let target = thread.clone();
            IconButton::new(format!("{}-{id}", action.label()), icon)
                .label(format!("{} {}", action.label(), thread.title))
                .tooltip(action.label())
                .variant(variant)
                .size(ButtonSize::IconSm)
                .disabled(is_pending)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.ask(action, &target, cx);
                }))
        };
        let (screen, target) = (cx.weak_entity(), thread.clone());
        let row = div()
            .id(ElementId::Name(id.clone().into()))
            .flex()
            .items_center()
            .gap_8()
            .size_full()
            .px_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(thread.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(description),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap_2()
                    .child(button(
                        Action::Unarchive,
                        IconName::ArchiveX,
                        ButtonVariant::Outline,
                    ))
                    .child(button(
                        Action::Delete,
                        IconName::Trash,
                        ButtonVariant::DestructiveOutline,
                    )),
            )
            .context_menu(move |menu, _, _| {
                [Action::Unarchive, Action::Delete]
                    .into_iter()
                    .fold(menu, |menu, action| {
                        let (screen, target) = (screen.clone(), target.clone());
                        menu.item(
                            PopupMenuItem::new(action.label()).on_click(move |_, _, cx| {
                                let _ = screen.update(cx, |this, cx| this.ask(action, &target, cx));
                            }),
                        )
                    })
            });
        let line = if is_first {
            theme.colors.border.opacity(0.)
        } else {
            theme.colors.border.opacity(0.5)
        };
        div()
            .h(px(ROW_HEIGHT))
            .w_full()
            .border_t_1()
            .border_color(line)
            .child(row)
    }

    /// The rows of one group near the visible part, with the room of the others.
    fn section(
        &self,
        id: &str,
        group: &Group,
        top: f32,
        view: &std::ops::Range<f32>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let near = near(group.threads.len(), top, view);
        let rows = group.threads[near.clone()]
            .iter()
            .enumerate()
            .map(|(at, thread)| self.row(thread, near.start + at == 0, theme, cx));
        let room = |rows: usize| div().h(px(rows as f32 * ROW_HEIGHT));
        SettingsSection::new(id.to_owned(), group.title.clone())
            .icon(gpui_kit::component::IconName::Folder)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(room(near.start))
                    .children(rows)
                    .child(room(group.threads.len() - near.end)),
            )
    }

    /// The page without threads: loading, failed or empty.
    fn status(&self) -> SettingsSection {
        let has = |state: fn(&Answer) -> bool| self.answers.values().any(state);
        let row = if has(|it| matches!(it, Answer::Loading)) {
            SettingsRow::new("archived-state", copy::LOADING)
                .description(copy::LOADING_NOTE)
                .control(
                    Spinner::new("archived-loading")
                        .size(SpinnerSize::Sm)
                        .tone(SpinnerTone::Muted),
                )
        } else if has(|it| matches!(it, Answer::Failed)) {
            SettingsRow::new("archived-state", copy::FAILED).description(copy::FAILED_NOTE)
        } else {
            SettingsRow::new("archived-state", copy::EMPTY).description(copy::EMPTY_NOTE)
        };
        SettingsSection::new("archive", copy::ARCHIVED_THREADS).child(row)
    }
}

/// The rows of a group whose list starts at `top` that touch `view`.
fn near(count: usize, top: f32, view: &std::ops::Range<f32>) -> std::ops::Range<usize> {
    let row = |at: f32| ((at - top) / ROW_HEIGHT).max(0.);
    let start = (row(view.start).floor() as usize).min(count);
    let end = (row(view.end).ceil() as usize).min(count);
    start..end.max(start)
}

impl Render for ArchivedScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let root = div()
            .relative()
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground);
        if !self.is_recorded
            && self.answers.is_empty()
            && let Some(notice) = ServerState::read(cx).notice()
        {
            return root.child(notice);
        }
        let mut page = SettingsPageContainer::new("archived-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        if self.groups.is_empty() {
            page = page.child(self.status());
        }
        let scrolled = -f32::from(self.scroll.offset().y);
        let height = f32::from(window.viewport_size().height);
        let view = scrolled - OVERSCAN..scrolled + height + OVERSCAN;
        let mut top = TITLE_HEIGHT;
        for (at, group) in self.groups.iter().enumerate() {
            // A search for the archive leads to the first group, as in the web app.
            let id = if at == 0 {
                "archive"
            } else {
                group.id.as_str()
            };
            page = page.child(self.section(id, group, top, &view, &theme, cx));
            top += group.threads.len() as f32 * ROW_HEIGHT + TITLE_HEIGHT;
        }
        let question = self.asked.as_ref().map(|thread| {
            let screen = cx.weak_entity();
            AlertDialog::new("archived-delete")
                .open(true)
                .title(copy::delete_question(&thread.title))
                .description(copy::DELETE_NOTE)
                .cancel_label(copy::CANCEL)
                .confirm_label(copy::CONFIRM)
                .destructive(true)
                .on_open_change(move |is_open, _, cx| {
                    let _ = screen.update(cx, |this, cx| {
                        if !is_open {
                            this.asked = None;
                            cx.notify();
                        }
                    });
                })
                .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(thread) = this.asked.take() {
                        this.act(Action::Delete, &thread, cx);
                    }
                }))
        });
        root.child(
            div()
                .id("settings-archived")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(page),
        )
        .children(question)
    }
}

pub const SCREEN_ID: &str = "S8";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        ArchivedScreen::new(cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
