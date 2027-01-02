//! The rows of the sidebar (`SidebarThreadRow.tsx`, `SidebarProjectFolderHeader.tsx`).

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::Escape;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::card;
use super::cards::status_icon;
use super::commands::{Op, can_reorder};
use super::list::{Dot, Entry, Kind, Shelf, ThreadRow};
use super::menu::{OnPick, Pick, fill, project_entries};
use super::model::{Section, Status};
use super::{MINUTE_MS, SidebarView, strings};
use crate::screens::thread::composer;
use crate::theme::Theme;
use crate::ui::{
    BrandIcon, ButtonSize, ButtonVariant, IconButton, InlineButton, InputField, InputSize, Tooltip,
};

const ROW_HEIGHT: f32 = 36.0;
const SHELF_HEIGHT: f32 = 32.0;
/// Names the pages of older settled threads read for the Settled shelf.
pub(super) const SETTLED_SCOPE: &str = "settled";
/// Lines a title up with the folder's name, past its icon.
/// The least room of a thread's age.
const TIME_WIDTH: f32 = 12.;
const NESTED_INSET: f32 = 36.0;
/// Shorter than its place in the list, whose rows are all as high as a thread.
const FOLDER_HEIGHT: f32 = 32.0;

pub(super) fn thread_key(id: &str) -> String {
    format!("thread:{id}")
}

/// Names an entry across rebuilds, for its focus.
pub(super) fn entry_key(entry: &Entry) -> String {
    match entry {
        Entry::Project { key, .. } => format!("folder:{key}"),
        Entry::Group { id, .. } => format!("group:{id}"),
        Entry::Snoozed { .. } => "snoozed".to_owned(),
        Entry::Older { scope, .. } => format!("older:{scope}"),
        Entry::Shelf {
            shelf: Shelf::Working,
            ..
        } => "working".to_owned(),
        Entry::Shelf {
            shelf: Shelf::Settled,
            ..
        } => "settled".to_owned(),
        Entry::Recent { .. } => "recent".to_owned(),
        Entry::More { .. } => "more".to_owned(),
        Entry::Thread { row, .. } => thread_key(&row.id),
    }
}

/// The thread a sidebar row drag carries.
#[derive(Clone)]
struct DraggedThread {
    id: String,
    title: SharedString,
}

impl Render for DraggedThread {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        div()
            .px_2()
            .py_1()
            .rounded(theme.sizes.control_radius)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .text_sm()
            .text_color(theme.colors.foreground)
            .child(self.title.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Muted,
    /// How old a thread is (`text-secondary-label`).
    Age,
    Info,
    Warning,
    Guest,
    Error,
    Success,
}

impl Tone {
    pub fn color(self, theme: &Theme) -> Hsla {
        let colors = &theme.colors;
        match self {
            Self::Muted => colors.sidebar_muted_foreground,
            Self::Age => colors.sidebar_secondary_label,
            Self::Info => colors.info_foreground,
            Self::Warning => colors.warning_foreground,
            Self::Guest => colors.guest_foreground,
            Self::Error => colors.error_foreground,
            Self::Success => colors.success_foreground,
        }
    }
}

/// What a thread is doing, in a word; `None` at rest.
pub fn status_label(status: Status, unread: bool) -> Option<(String, Tone)> {
    let (label, tone) = match status {
        Status::Preparing => (strings::SETTING_UP, Tone::Info),
        Status::Working => (strings::WORKING, Tone::Info),
        Status::Waiting => (strings::WAITING, Tone::Muted),
        Status::Approval => (strings::APPROVAL, Tone::Warning),
        Status::Input => (strings::INPUT, Tone::Info),
        Status::Request => (strings::REQUEST, Tone::Guest),
        Status::Limited => (strings::LIMITED, Tone::Warning),
        Status::Failed => (strings::FAILED, Tone::Error),
        Status::Ready if unread => (strings::DONE, Tone::Success),
        Status::Ready => return None,
    };
    Some((label.to_owned(), tone))
}

/// The end of a row: when it wakes, what it is doing, or how old it is.
pub fn trailing_label(row: &ThreadRow, now_ms: i64) -> (String, Tone) {
    if let Some(wake) = row.wake_ms {
        if wake >= super::snooze::INDEFINITE_UNTIL_MS {
            return (strings::INDEFINITE_WAKE.to_owned(), Tone::Info);
        }
        let minutes = (wake / MINUTE_MS - now_ms / MINUTE_MS).max(1);
        let label = if minutes < 60 {
            format!("{minutes}m")
        } else if minutes < 24 * 60 {
            format!("{}h", (minutes + 59) / 60)
        } else {
            format!("{}d", (minutes + 24 * 60 - 1) / (24 * 60))
        };
        return (label, Tone::Info);
    }
    let status = match row.status {
        Status::Preparing => Some((strings::SETTING_UP, Tone::Info)),
        Status::Working if row.goal => Some((strings::GOAL, Tone::Info)),
        Status::Working => Some((strings::WORKING, Tone::Info)),
        Status::Waiting => Some((strings::WAITING, Tone::Muted)),
        Status::Approval => Some((strings::APPROVAL, Tone::Warning)),
        Status::Input => Some((strings::INPUT, Tone::Info)),
        Status::Request => Some((strings::REQUEST, Tone::Guest)),
        Status::Limited => Some((strings::LIMITED, Tone::Warning)),
        Status::Failed => Some((strings::FAILED, Tone::Error)),
        Status::Ready if row.woke => Some((strings::WOKE, Tone::Warning)),
        Status::Ready if row.unread => Some((strings::DONE, Tone::Success)),
        Status::Ready => None,
    };
    if let Some((label, tone)) = status {
        return (label.to_owned(), tone);
    }
    let label = row.activity_ms.map_or_else(String::new, |at| {
        let minutes = (now_ms - at).max(0) / MINUTE_MS;
        match minutes {
            0 => strings::NOW.to_owned(),
            1..60 => format!("{minutes}m"),
            60..1440 => format!("{}h", minutes / 60),
            _ => format!("{}d", minutes / (24 * 60)),
        }
    });
    (label, Tone::Age)
}

fn dot_color(dot: Dot, theme: &Theme) -> Hsla {
    match dot {
        Dot::Attention => theme.colors.warning,
        Dot::Failed => theme.colors.error,
        Dot::Unread => theme.colors.success,
        Dot::Working => theme.colors.info,
    }
}

fn dot_label(dot: Dot) -> &'static str {
    match dot {
        Dot::Attention => strings::NEEDS_YOU,
        Dot::Failed => strings::DOT_FAILED,
        Dot::Unread => strings::DOT_DONE,
        Dot::Working => strings::DOT_WORKING,
    }
}

impl SidebarView {
    fn focus_of(&mut self, key: &str, cx: &mut Context<Self>) -> FocusHandle {
        self.focus
            .entry(key.to_owned())
            .or_insert_with(|| cx.focus_handle().tab_stop(true))
            .clone()
    }

    /// Up and down move between rows, also to one that is not drawn yet; F2 renames.
    pub(super) fn on_list_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rename.is_some() {
            return;
        }
        let at = self.list.entries.iter().position(|entry| {
            let focus = self.focus.get(&entry_key(entry));
            focus.is_some_and(|focus| focus.is_focused(window))
        });
        let Some(at) = at else {
            return;
        };
        let last = self.list.entries.len() - 1;
        let next = match event.keystroke.key.as_str() {
            "down" => (at + 1).min(last),
            "up" => at.saturating_sub(1),
            "home" => 0,
            "end" => last,
            "f2" => {
                if let Some(id) = self.result(at) {
                    self.start_rename(&id, window, cx);
                }
                return;
            }
            "escape" if !self.selected.is_empty() => {
                self.selected.clear();
                cx.notify();
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        self.scroll.scroll_to_reveal_item(next);
        let key = self.list.entries.get(next).map(entry_key);
        if let Some(key) = key {
            let focus = self.focus_of(&key, cx);
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    pub(super) fn render_entry(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let entry = self.list.entries.get(index)?.clone();
        let focus = self.focus_of(&entry_key(&entry), cx);
        let theme = self.theme.clone();
        let row = h_flex()
            .id(SharedString::from(entry_key(&entry)))
            .group("sidebar-row")
            .track_focus(&focus)
            .h(px(ROW_HEIGHT))
            .w_full()
            .gap_2p5()
            .px(theme.sizes.sidebar_row_content_inset)
            .rounded(theme.sizes.control_radius)
            .cursor_pointer()
            .hover(|row| row.bg(theme.colors.sidebar_row_hover))
            .focus_visible(|row| row.border_1().border_color(theme.colors.ring));
        Some(match entry {
            Entry::Project { .. } => self.render_folder(row, entry, cx),
            Entry::Group {
                id,
                name,
                thread_id,
                collapsed,
                count,
                dot,
            } => self.render_group(row, id, name, thread_id, *collapsed, *count, *dot, cx),
            Entry::Snoozed { count, expanded } => row
                .role(Role::Button)
                .aria_label(format!("{} {count}", strings::SNOOZED_SHELF))
                .text_color(theme.colors.sidebar_muted_foreground)
                .aria_expanded(expanded)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.snoozed_expanded = !this.snoozed_expanded;
                    this.rebuild(cx);
                }))
                .child(div().flex_1().child(strings::SNOOZED_SHELF))
                .child(count.to_string())
                .child(chevron(expanded))
                .into_any_element(),
            Entry::Older {
                scope,
                project_ids,
                count,
            } => {
                let loading = self.older.loading.contains(&scope);
                let text = if loading {
                    strings::LOADING.to_owned()
                } else if self.older.failed.contains(&scope) {
                    strings::OLDER_FAILED.to_owned()
                } else if count == 1 {
                    strings::OLDER_ONE.to_owned()
                } else {
                    strings::OLDER.replace("{count}", &count.to_string())
                };
                row.pl(px(NESTED_INSET))
                    .role(Role::Button)
                    .aria_label(text.clone())
                    .text_color(theme.colors.sidebar_muted_foreground)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.load_older(scope.clone(), &project_ids, cx);
                    }))
                    .child(div().flex_1().truncate().child(text))
                    .child(chevron(true))
                    .into_any_element()
            }
            Entry::Thread {
                row: thread,
                nested,
                kind,
            } => self.render_thread(row, index, &thread, (nested, kind), window, cx),
            Entry::Shelf {
                shelf,
                count,
                expanded,
            } => {
                let name = match shelf {
                    Shelf::Working => strings::WORKING,
                    Shelf::Settled => strings::SETTLED,
                };
                let hint = shelf == Shelf::Settled && expanded && count > 0;
                let header = row
                    .role(Role::Button)
                    .aria_label(format!("{name} {count}"))
                    .aria_expanded(expanded)
                    .h(px(SHELF_HEIGHT))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.colors.sidebar_muted_foreground)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_shelf(shelf, cx)))
                    .child(div().flex_1().child(name))
                    .child(
                        div()
                            .font_weight(FontWeight::NORMAL)
                            .child(count.to_string()),
                    )
                    .child(chevron(expanded));
                div()
                    .w_full()
                    .child(header)
                    .when(hint, |all| {
                        all.child(
                            div()
                                .px_2()
                                .pb_1p5()
                                .text_xs()
                                .text_color(theme.colors.sidebar_muted_foreground.opacity(0.8))
                                .child(strings::SETTLED_HINT),
                        )
                    })
                    .into_any_element()
            }
            Entry::Recent { count } => h_flex()
                .w_full()
                .h(px(SHELF_HEIGHT))
                .px_2()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.sidebar_muted_foreground)
                .child(div().flex_1().child(strings::RECENT))
                .child(
                    div()
                        .font_weight(FontWeight::NORMAL)
                        .child(count.to_string()),
                )
                .into_any_element(),
            Entry::More { count, project_ids } => {
                let text = if self.older.loading.contains(SETTLED_SCOPE) {
                    strings::LOADING.to_owned()
                } else if self.older.failed.contains(SETTLED_SCOPE) {
                    strings::OLDER_FAILED.to_owned()
                } else {
                    strings::SHOW_MORE.replace("{count}", &count.to_string())
                };
                row.role(Role::Button)
                    .aria_label(text.clone())
                    .text_color(theme.colors.sidebar_muted_foreground)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_more(&project_ids, cx);
                    }))
                    .child(Icon::new(IconName::ChevronDown).size(px(16.)))
                    .child(div().flex_1().truncate().child(text))
                    .into_any_element()
            }
        })
    }

    fn render_group(
        &mut self,
        row: Stateful<Div>,
        id: &str,
        name: &str,
        thread_id: &str,
        collapsed: bool,
        count: usize,
        dot: Option<Dot>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme.clone();
        let key = format!("group:{id}");
        if let Some(rename) = self.rename_group.as_ref().filter(|rename| rename.id == id) {
            let input = rename.input.clone();
            return row
                .h(px(FOLDER_HEIGHT))
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    this.rename_group = None;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div().flex_1().child(
                        InputField::new("sidebar-rename-group", input)
                            .size(InputSize::Compact)
                            .aria_label(strings::GROUP_NAME),
                    ),
                )
                .into_any_element();
        }
        let label = match dot {
            Some(dot) => format!("{name}{}", dot_label(dot)),
            None => name.to_owned(),
        };
        let view = cx.weak_entity();
        let pick_id = thread_id.to_owned();
        let on_pick: OnPick = Rc::new(move |pick, window, cx| {
            let _ = view.update(cx, |this, cx| this.pick(&pick_id, pick, window, cx));
        });
        let entries = vec![
            super::menu::Entry {
                label: strings::RENAME_GROUP.to_owned(),
                icon: Some(IconName::Pencil),
                pick: Some(Pick::RenameGroup {
                    id: id.to_owned(),
                    name: name.to_owned(),
                }),
                ..super::menu::Entry::default()
            },
            super::menu::Entry {
                label: strings::REMOVE_GROUP.to_owned(),
                icon: Some(IconName::Trash),
                pick: Some(Pick::RemoveGroup { id: id.to_owned() }),
                destructive: true,
                ..super::menu::Entry::default()
            },
        ];
        row.h(px(FOLDER_HEIGHT))
            .role(Role::Button)
            .aria_label(label)
            .aria_expanded(!collapsed)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&key, cx)))
            .child(
                Icon::new(IconName::Folder)
                    .size(px(16.))
                    .text_color(theme.colors.sidebar_muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(name.to_owned()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.colors.sidebar_muted_foreground)
                    .child(count.to_string()),
            )
            .children(dot.map(|dot| div().size(px(6.)).rounded_full().bg(dot_color(dot, &theme))))
            .child(chevron(!collapsed))
            .context_menu(move |menu, window, cx| fill(menu, &entries, &on_pick, window, cx))
            .into_any_element()
    }

    fn render_folder(
        &mut self,
        row: Stateful<Div>,
        entry: Entry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Entry::Project {
            key,
            title,
            collapsed,
            pinned,
            can_pin,
            project_ids,
            root,
            hidden,
            dot,
            icon,
        } = entry
        else {
            return row.into_any_element();
        };
        let environment = project_ids.first().map(|id| self.environment_of(id));
        let icon = self.project_icon(environment.unwrap_or_default(), &icon, cx);
        let theme = &self.theme;
        let name = match dot {
            Some(dot) => format!("{title}{}", dot_label(dot)),
            None => title.clone(),
        };
        let new_thread = strings::NEW_THREAD_IN.replace("{project}", &title);
        let first = project_ids.clone();
        let entries = project_entries(
            (can_pin && self.can_pin_projects(cx)).then_some(pinned),
            can_pin,
        );
        let view = cx.weak_entity();
        let on_pick: OnPick = Rc::new(move |pick, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.pick_project(&project_ids, &root, &pick, window, cx);
            });
        });
        row.h(px(FOLDER_HEIGHT))
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(!collapsed)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&key, cx)))
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .children(dot.map(|dot| div().size(px(6.)).rounded_full().bg(dot_color(dot, theme))))
            .when(collapsed && hidden > 0, |row| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.sidebar_muted_foreground)
                        .group_hover("sidebar-row", |count| count.invisible())
                        .child(hidden.to_string()),
                )
            })
            .child(
                div()
                    .invisible()
                    .group_hover("sidebar-row", |button| button.visible())
                    .child(
                        IconButton::new("folder-new-thread", IconName::SquarePen)
                            .label(new_thread.clone())
                            .tooltip(new_thread)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconXs)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.pick_project(&first, "", &Pick::NewThread, window, cx);
                            })),
                    ),
            )
            .child(chevron(!collapsed))
            .context_menu(move |menu, window, cx| fill(menu, &entries, &on_pick, window, cx))
            .into_any_element()
    }

    /// The mark of a thread that runs on another machine, named on hover.
    fn machine_mark(&self, id: &str) -> Option<impl IntoElement + use<>> {
        let machine = SharedString::from(self.sources.machine_of(id)?.to_owned());
        let color = self.theme.colors.sidebar_muted_foreground;
        Some(
            div()
                .id(SharedString::from(format!("sidebar-machine-{id}")))
                .aria_label(machine.clone())
                .child(Icon::new(IconName::Server).size_3().text_color(color))
                .tooltip(move |window, cx| Tooltip::new(machine.clone()).build(window, cx)),
        )
    }

    fn render_thread(
        &mut self,
        row: Stateful<Div>,
        index: usize,
        thread: &ThreadRow,
        (nested, kind): (bool, Kind),
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme.clone();
        let id = thread.id.clone();
        let open = self.open_thread.as_deref() == Some(id.as_str());
        let searching = !self.query(cx).is_empty();
        let chosen = self.selected.contains(&id) || (searching && index == self.highlighted);
        let row = row
            .when(nested, |row| row.pl(px(NESTED_INSET)))
            .when(open, |row| row.bg(theme.colors.sidebar_row_active))
            .when(chosen && !open, |row| {
                row.bg(theme.colors.sidebar_row_selected)
            });
        if let Some(rename) = self.rename.as_ref().filter(|rename| rename.thread_id == id) {
            return row
                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                    this.rename = None;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div().flex_1().child(
                        InputField::new("sidebar-rename", rename.input.clone())
                            .size(InputSize::Compact)
                            .aria_label(strings::THREAD_TITLE),
                    ),
                )
                .into_any_element();
        }
        let (mut label, mut tone) = trailing_label(thread, self.now_ms);
        // A one-line row outside a folder has no room for a status: it says its age.
        if kind == Kind::Slim && thread.wake_ms.is_none() && !thread.woke {
            let aged = ThreadRow {
                status: Status::Ready,
                unread: false,
                ..thread.clone()
            };
            (label, tone) = trailing_label(&aged, self.now_ms);
        }
        // Threads that need nothing step back, so the ones that do stand out.
        let receded = !open
            && !thread.unread
            && !thread.woke
            && thread.section == Section::Settled
            && matches!(
                thread.status,
                Status::Preparing | Status::Working | Status::Waiting | Status::Ready
            );
        let view = cx.weak_entity();
        let on_pick: OnPick = {
            let (view, id) = (view.clone(), id.clone());
            Rc::new(move |pick, window, cx| {
                let _ = view.update(cx, |this, cx| this.pick(&id, pick, window, cx));
            })
        };
        let slot_pick = on_pick.clone();
        let menu = {
            let id = id.clone();
            move |menu, window: &mut Window, cx: &mut Context<_>| {
                let entries = view
                    .read_with(cx, |this, cx| this.thread_menu(&id, cx))
                    .unwrap_or_default();
                fill(menu, &entries, &on_pick, window, cx)
            }
        };
        let click = id.clone();
        let is_woke = thread.woke && thread.status == Status::Ready;
        let hover = thread.clone();
        let target = id.clone();
        let selected = theme.colors.sidebar_row_selected;
        let drop_bg = theme.colors.sidebar_row_selected;
        let can_drag = !nested
            && kind == Kind::Card
            && self.can_operate(cx)
            && can_reorder(
                thread.section,
                searching,
                self.settings.flat,
                self.preference("sidebarWorkingShelfEnabled", true),
            )
            && match thread.section {
                Section::Pinned => self.capability("threadPinReorder"),
                Section::Active => self.capability("threadActiveReorder"),
                Section::Snoozed | Section::Settled => false,
            };
        let ground = if open {
            theme.colors.sidebar_row_active
        } else {
            theme.colors.sidebar_row_hover
        };
        let row = row
            .role(Role::Button)
            .tooltip(move |window, cx| card::build(&hover, window, cx))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(selected))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                composer::state::drop_on_thread(&target, paths.paths().to_vec(), cx);
                this.open(&target, cx);
            }))
            .aria_label(format!("{}, {label}", thread.title))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.on_thread_click(&click, event, window, cx);
            }));
        let row = if can_drag {
            let dragged = DraggedThread {
                id: id.clone(),
                title: thread.title.clone().into(),
            };
            let target = id.clone();
            row.cursor_grab()
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedThread>(move |style, _, _, _| style.bg(drop_bg))
                .on_drop(
                    cx.listener(move |this, dragged: &DraggedThread, window, cx| {
                        cx.stop_propagation();
                        this.drop_thread(&dragged.id, &target, window.window_handle(), cx);
                    }),
                )
        } else {
            row
        };
        let icon = self.row_project_icon(thread, kind, cx);
        let theme = &self.theme;
        let title = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_sm()
            .when(!receded, |title| title.font_weight(FontWeight::MEDIUM))
            .when(receded, |title| {
                let full = theme.colors.sidebar_foreground;
                title
                    .text_color(full.opacity(0.75))
                    .group_hover("sidebar-row", move |title| title.text_color(full))
            })
            .child(thread.title.clone());
        let unsent = (!open && self.unsent.contains(&id)).then(|| {
            div()
                .id("unsent")
                .flex_none()
                .tooltip(|window, cx| Tooltip::new(strings::UNSENT_DRAFT).build(window, cx))
                .child(
                    Icon::new(IconName::SquarePen)
                        .size_3()
                        .text_color(theme.colors.sidebar_muted_foreground),
                )
        });
        let pin = (thread.pinned && thread.section != Section::Snoozed).then(|| {
            self.icon_button(
                "unpin",
                IconName::Pin,
                strings::UNPIN,
                id.clone(),
                Pick::Unpin,
                cx,
            )
        });
        let menu_button = div()
            .opacity(0.6)
            .child(
                KitButton::new("thread-actions")
                    .icon(IconName::Ellipsis)
                    .ghost()
                    .xsmall()
                    .tab_stop(false)
                    .accessibility_label(strings::THREAD_ACTIONS)
                    .tooltip(strings::THREAD_ACTIONS)
                    .dropdown_menu(menu.clone()),
            )
            .into_any_element();
        let has_meta = self.has_meta(thread);
        // A card tells its provider only once the cards use different ones.
        let provider = self
            .render_provider(thread)
            .filter(|_| kind != Kind::Card || self.list.shows_card_providers);

        if kind == Kind::Card {
            let project = div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(self.theme.colors.sidebar_secondary_label)
                .children(thread.card.project.clone());
            let top = h_flex()
                .w_full()
                .h(px(20.))
                .gap_1p5()
                .children(unsent)
                .children(icon)
                .children(pin)
                .child(project)
                .children(self.profile_chip(thread))
                .child(self.card_slot(thread, ground, menu_button, &slot_pick, cx));
            let second = h_flex()
                .w_full()
                .mt_1()
                .h(px(20.))
                .gap_1p5()
                .child(title)
                .children(provider.filter(|_| !has_meta));
            let meta = has_meta.then(|| self.meta_line(thread, cx).mt_0p5());
            return row
                .h_auto()
                .flex_col()
                .items_start()
                .gap_0()
                .py(px(8.))
                .child(top)
                .child(second)
                .children(meta)
                .context_menu(menu)
                .into_any_element();
        }

        let slot = h_flex()
            .h_full()
            .flex_shrink_0()
            .gap_1()
            .children(self.machine_mark(&thread.id))
            .child(
                // The quick action lies over the status and is drawn from the start: the
                // engine panics when a hover changes `display`.
                h_flex()
                    .relative()
                    .h_full()
                    .justify_end()
                    .min_w(px(TIME_WIDTH))
                    .child(self.render_status(thread, label, tone, cx))
                    .child(
                        h_flex()
                            .when(!is_woke, |action| {
                                action.absolute().right_0().top_0().bottom_0()
                            })
                            .invisible()
                            .group_hover("sidebar-row", |action| action.visible())
                            .children(self.quick_action(thread, cx)),
                    ),
            )
            .child(menu_button);
        if nested && self.settings.multiline_rows {
            let top = h_flex()
                .w_full()
                .h(px(24.))
                .gap_2p5()
                .child(title)
                .children(provider.filter(|_| !has_meta))
                .children(unsent)
                .children(pin)
                .child(slot);
            let meta = has_meta.then(|| self.meta_line(thread, cx).mt_0p5());
            return row
                .h_auto()
                .flex_col()
                .items_start()
                .justify_center()
                .gap_0()
                .py_1p5()
                .child(top)
                .children(meta)
                .context_menu(menu)
                .into_any_element();
        }
        row.children(icon)
            .child(title)
            .children(unsent)
            .children(pin)
            .children(self.terminal_mark(thread, cx))
            .children(self.issue_badge(thread, cx))
            .children(provider)
            .children(self.profile_chip(thread))
            .child(slot)
            .context_menu(menu)
            .into_any_element()
    }

    pub(super) fn render_status(
        &self,
        thread: &ThreadRow,
        label: String,
        tone: Tone,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        if thread.woke && thread.status == Status::Ready {
            let id = thread.id.clone();
            return div()
                .id("woke")
                .tooltip(|window, cx| Tooltip::new(strings::DISMISS_WOKE).build(window, cx))
                .child(
                    InlineButton::new("dismiss-woke", label).on_click(cx.listener(
                        move |this, _, window, cx| {
                            cx.stop_propagation();
                            let at = crate::screens::snooze::iso_from_ms(this.now_ms);
                            this.send(&id, Op::Visit { at }, window.window_handle(), cx);
                        },
                    )),
                )
                .into_any_element();
        }
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .text_xs()
            .text_color(tone.color(theme))
            .group_hover("sidebar-row", |label| label.invisible())
            // A folder row has no status line, so the status takes the time's place.
            .children(
                status_icon(thread)
                    .filter(|_| tone != Tone::Age && thread.wake_ms.is_none())
                    .map(|icon| Icon::new(icon).size(px(12.))),
            )
            .when(thread.wake_ms.is_some(), |row| {
                row.child(Icon::new(IconName::AlarmClock).size(px(12.)))
            })
            .child(label)
            .into_any_element()
    }

    /// The provider's mark and name, which stay while the row is pointed at.
    pub(super) fn render_provider(&self, thread: &ThreadRow) -> Option<Div> {
        let name = thread.provider.clone()?;
        let colors = &self.theme.colors;
        let mark = thread
            .driver
            .as_deref()
            .and_then(BrandIcon::of)
            .map(|mark| {
                let mark = mark.size(px(14.)).color(colors.sidebar_muted_foreground);
                div().flex_none().opacity(0.6).child(mark)
            });
        let row = h_flex()
            .flex_shrink_0()
            .gap_1()
            .text_xs()
            .text_color(colors.sidebar_secondary_label);
        Some(
            row.children(mark)
                .child(div().max_w(px(96.)).truncate().child(name)),
        )
    }

    fn icon_button(
        &self,
        name: &'static str,
        icon: IconName,
        label: &'static str,
        id: String,
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> IconButton {
        IconButton::new(name, icon)
            .label(label)
            .tooltip(label)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .disabled(!self.can_operate(cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.pick(&id, pick.clone(), window, cx);
            }))
    }

    fn quick_action(&self, thread: &ThreadRow, cx: &mut Context<Self>) -> Option<IconButton> {
        let id = thread.id.clone();
        if !self.settings.loaded {
            return None;
        }
        Some(match thread.section {
            Section::Snoozed => self.icon_button(
                "wake",
                IconName::AlarmClockOff,
                strings::WAKE_NOW,
                id,
                Pick::Wake,
                cx,
            ),
            Section::Settled => self.icon_button(
                "unsettle",
                IconName::Undo2,
                strings::UNSETTLE,
                id,
                Pick::Unsettle,
                cx,
            ),
            Section::Pinned | Section::Active => self.icon_button(
                "settle",
                IconName::Check,
                strings::SETTLE,
                id,
                Pick::Settle,
                cx,
            ),
        })
    }

    /// Ctrl or Command adds a thread to the chosen ones, Shift takes a range, a second click
    /// renames.
    fn on_thread_click(
        &mut self,
        id: &str,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            match self.selected.iter().position(|held| held == id) {
                Some(at) => {
                    self.selected.remove(at);
                }
                None => self.selected.push(id.to_owned()),
            }
            self.anchor = Some(id.to_owned());
            cx.notify();
        } else if modifiers.shift {
            self.choose_range(id);
            cx.notify();
        } else if event.click_count() == 2 {
            self.start_rename(id, window, cx);
        } else {
            self.open(id, cx);
        }
    }

    fn choose_range(&mut self, id: &str) {
        let threads: Vec<&str> = self
            .list
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Thread { row, .. } => Some(row.id.as_str()),
                _ => None,
            })
            .collect();
        let at = |id: &str| threads.iter().position(|held| *held == id);
        let anchor = self.anchor.as_deref().or(self.open_thread.as_deref());
        let (Some(from), Some(to)) = (anchor.and_then(at).or_else(|| at(id)), at(id)) else {
            return;
        };
        let range = from.min(to)..=from.max(to);
        self.selected = threads[range].iter().map(|id| (*id).to_owned()).collect();
    }
}

fn chevron(open: bool) -> Icon {
    let icon = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    Icon::new(icon).size(px(12.))
}
