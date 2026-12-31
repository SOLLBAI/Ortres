//! The changed files beside a diff. Used by the diff tab and by the review of a pull request.

mod strings;
mod tree;

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::*;
use ortres_shared::changed_file_kind::is_test_changed_file;

use super::patch::{Change, Document};
use super::view::change_color;
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::shared::{tool_button, toolbar};
use crate::screens::thread::panel::tree::{TreeRow, step, tree_row};
use crate::theme::Theme;

pub const SCREEN_ID: &str = "D4";
pub const IMPLEMENTED: bool = true;

/// The list stands inside the diff tab, so its address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// No tab of its own: [`super::part`] shows the list beside the diff.
pub fn part(_: &Entity<ThreadContext>, _: &mut Window, _: &mut App) -> Option<AnyView> {
    None
}

pub type OnSelect = Rc<dyn Fn(&str, &mut Window, &mut App)>;

pub struct ChangedFiles {
    document: Arc<Document>,
    hide_tests: bool,
    closed: HashSet<String>,
    rows: Vec<tree::Row>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    at: Option<usize>,
    on_select: OnSelect,
}

impl ChangedFiles {
    pub fn new(on_select: OnSelect, cx: &mut Context<Self>) -> Self {
        Self {
            document: Arc::default(),
            hide_tests: false,
            closed: HashSet::new(),
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            at: None,
            on_select,
        }
    }

    pub fn set_document(
        &mut self,
        document: Arc<Document>,
        hide_tests: bool,
        cx: &mut Context<Self>,
    ) {
        self.document = document;
        self.hide_tests = hide_tests;
        self.lay_out(cx);
    }

    fn files(&self) -> Vec<(usize, &str)> {
        let files = self.document.files.iter().enumerate();
        files
            .filter(|(_, file)| !(self.hide_tests && is_test_changed_file(&file.path)))
            .map(|(index, file)| (index, file.path.as_str()))
            .collect()
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let at = self.at.and_then(|at| Some(self.rows.get(at)?.path.clone()));
        self.rows = tree::rows(&self.files(), &self.closed);
        self.at = at.and_then(|path| self.rows.iter().position(|row| row.path == path));
        cx.notify();
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.at = Some(index);
        if row.file.is_some() {
            (self.on_select.clone())(&row.path, window, cx);
            cx.notify();
            return;
        }
        if !self.closed.remove(&row.path) {
            self.closed.insert(row.path);
        }
        self.lay_out(cx);
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        if self.closed.is_empty() {
            let open = tree::rows(&self.files(), &HashSet::new());
            let folders = open.into_iter().filter(|row| row.file.is_none());
            self.closed = folders.map(|row| row.path).collect();
        } else {
            self.closed.clear();
        }
        self.lay_out(cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let here = self.at.and_then(|at| Some((at, self.rows.get(at)?)));
        let folder_open = here
            .filter(|(_, row)| row.file.is_none())
            .map(|(_, row)| !self.closed.contains(&row.path));
        match (key, here.map(|(at, _)| at)) {
            ("enter" | "space", Some(at)) => self.activate(at, window, cx),
            ("left", Some(at)) if folder_open == Some(true) => self.activate(at, window, cx),
            ("right", Some(at)) if folder_open == Some(false) => self.activate(at, window, cx),
            (key, at) => {
                let Some(at) = step(key, at, self.rows.len()) else {
                    return;
                };
                self.at = Some(at);
                self.scroll.scroll_to_item(at, ScrollStrategy::Center);
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn row(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let file = row.file.and_then(|file| self.document.files.get(file));
        let shown = TreeRow {
            depth: row.depth,
            name: row.name.clone().into(),
            open: row.file.is_none().then(|| !self.closed.contains(&row.path)),
            selected: false,
            focused: self.at == Some(index),
            color: file.map_or(theme.colors.foreground, |file| {
                change_color(file.change, theme)
            }),
        };
        tree_row(("changed-file", index), shown, theme)
            .on_click(cx.listener(move |this, _, window, cx| this.activate(index, window, cx)))
            .children(file.map(|file| {
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(change_color(file.change, theme))
                    .child(match file.change {
                        Change::Added => "A",
                        Change::Deleted => "D",
                        Change::Modified => "M",
                        Change::Renamed => "R",
                    })
            }))
            .into_any_element()
    }
}

impl Render for ChangedFiles {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Rc::new(Theme::installed(cx).clone());
        let all_open = self.closed.is_empty();
        let count = self.files().len();
        let row_theme = Rc::clone(&theme);
        div()
            .id("changed-files")
            .role(Role::Tree)
            .aria_label(strings::FILES)
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .child(
                toolbar(&theme, window)
                    .px_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .px_1()
                            .font_weight(FontWeight::MEDIUM)
                            .child(strings::FILES),
                    )
                    .child(
                        div()
                            .text_color(theme.colors.muted_foreground)
                            .child(count.to_string()),
                    )
                    .child(
                        tool_button(
                            "changed-files-fold",
                            Icon::new(if all_open {
                                AssetIcon::ChevronsDownUp
                            } else {
                                AssetIcon::ChevronsUpDown
                            }),
                            if all_open {
                                strings::COLLAPSE_ALL
                            } else {
                                strings::EXPAND_ALL
                            },
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "changed-files-rows",
                            self.rows.len(),
                            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                                range
                                    .map(|index| this.row(index, &row_theme, cx))
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .px_2()
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
