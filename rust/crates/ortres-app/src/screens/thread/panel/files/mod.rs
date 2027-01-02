//! The files of the project as a tree (`apps/web/src/components/files/FileBrowserPanel.tsx`).
//! A folder is read when it is opened.

pub mod menu;
mod strings;
mod tree;

use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::ThreadProjection;
use serde_json::json;

use self::menu::{ShowsError, file_menu};
use self::tree::{Entry, Row, Tree, read_entries, search_rows};
use super::shared::{
    Folder, READ_FILES, failure, folder, is_connected, is_sheet, may, message, tool_button, toolbar,
};
use super::tree::{TreeRow, step, tree_row};
use crate::live;
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{InputField, InputSize};

pub const SCREEN_ID: &str = "D3";
pub const IMPLEMENTED: bool = true;

/// Folders asked for at once while many open together.
const MOST_READS: usize = 4;
const MOST_MATCHES: u64 = 200;
const SEARCH_AFTER: Duration = Duration::from_millis(120);

/// The files are a tab of the thread page, so their address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// The files tab of the right panel.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    Some(cx.new(|cx| FileExplorer::new(context, window, cx)).into())
}

/// A file of the tree on its way to the message box, and what follows the pointer.
#[derive(Clone)]
pub struct DraggedFile {
    pub paths: Vec<String>,
}

/// Every selected file's mention, in selection order.
pub fn dragged_mentions(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| ortres_shared::composer_trigger::serialize_composer_file_link(path))
        .collect::<Vec<_>>()
        .join(" ")
}

impl Render for DraggedFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        div()
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_md)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.popover)
            .text_xs()
            .text_color(theme.colors.popover_foreground)
            .child(if self.paths.len() == 1 {
                self.paths[0].clone()
            } else {
                format!("{} files", self.paths.len())
            })
    }
}

struct Search {
    query: String,
    /// `None` until the first answer.
    found: Option<Vec<Entry>>,
    truncated: bool,
    closed: HashSet<String>,
    _wait: Task<()>,
}

/// The last step that could write files and has ended, and the last checkpoint
/// (`deriveWorkspaceMutationId`).
type Written = (Option<String>, Option<String>);

fn written(projection: &ThreadProjection) -> Option<Written> {
    let rows = projection.visible_turn_items.iter().rev();
    let step = rows
        .map(|row| &row.item)
        .find(|item| {
            matches!(
                item.str("type"),
                Some("command_execution" | "file_change" | "dynamic_tool" | "subagent")
            ) && !matches!(item.str("status"), Some("pending" | "running" | "waiting"))
        })
        .map(|item| item.id().to_owned());
    let checkpoint = projection.checkpoints.iter().last();
    let checkpoint = checkpoint.map(|row| row.id().to_owned());
    (step.is_some() || checkpoint.is_some()).then_some((step, checkpoint))
}

pub struct FileExplorer {
    context: Entity<ThreadContext>,
    folder: Option<Folder>,
    tree: Tree,
    written: Option<Written>,
    waiting: VecDeque<String>,
    reading: usize,
    expand_all: bool,
    error: Option<String>,
    search: Option<Search>,
    input: Entity<InputState>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    at: Option<usize>,
    /// Paths selected in the tree, in the order they were selected.
    selected: Vec<String>,
    /// The row a Shift click extends from.
    anchor: Option<String>,
    _subscriptions: [Subscription; 2],
}

impl ShowsError for FileExplorer {
    fn show_error(&mut self, title: String, cx: &mut Context<Self>) {
        self.error = Some(title);
        cx.notify();
    }
}

impl FileExplorer {
    pub fn new(
        context: Entity<ThreadContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = input_state(window, cx, strings::SEARCH);
        let typed = cx.subscribe(&input, |this: &mut Self, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let query = input.read(cx).value().trim().to_owned();
                this.search_for(query, cx);
            }
        });
        let follow = cx.observe(&context, |this: &mut Self, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            folder: None,
            tree: Tree::default(),
            written: None,
            waiting: VecDeque::new(),
            reading: 0,
            expand_all: false,
            error: None,
            search: None,
            input,
            rows: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            at: None,
            selected: Vec::new(),
            anchor: None,
            _subscriptions: [typed, follow],
        };
        this.follow(cx);
        this
    }

    /// Shows recorded folders, for pictures.
    pub(super) fn show_recorded(
        &mut self,
        folders: &[(&str, serde_json::Value)],
        cx: &mut Context<Self>,
    ) {
        self.folder = Some(Folder {
            cwd: "/work/shop".to_owned(),
            project: "shop".to_owned(),
        });
        for (folder, reply) in folders {
            if let Some((entries, _)) = read_entries(reply) {
                self.tree.read(folder, entries);
                self.tree.open.insert((*folder).to_owned());
            }
        }
        self.lay_out(cx);
    }

    /// Reads the folders again once the agent has written since they were read.
    fn note_written(&mut self, mark: Option<Written>, cx: &mut Context<Self>) {
        if mark.is_none() || mark == self.written {
            return;
        }
        self.written = mark;
        if self.tree.is_read("") {
            self.refresh(cx);
        }
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let timeline = self.context.read(cx).timeline();
        let mark = timeline.and_then(|it| written(it.state().projection.as_ref()?));
        let folder = folder(self.context.read(cx), cx);
        if folder != self.folder {
            self.folder = folder;
            self.tree = Tree::default();
            self.waiting.clear();
            self.error = None;
            self.selected.clear();
            self.anchor = None;
            self.lay_out(cx);
        }
        self.note_written(mark, cx);
        let waits = self.tree.is_read("") || self.tree.loading.contains("");
        if !waits && self.error.is_none() && self.folder.is_some() {
            self.read(String::new(), cx);
        }
    }

    fn read(&mut self, folder: String, cx: &mut Context<Self>) {
        if !is_connected(cx) || !may(READ_FILES, cx) || !self.tree.loading.insert(folder.clone()) {
            return;
        }
        self.waiting.push_back(folder);
        self.read_waiting(cx);
        cx.notify();
    }

    fn read_waiting(&mut self, cx: &mut Context<Self>) {
        let Some(cwd) = self.folder.as_ref().map(|folder| folder.cwd.clone()) else {
            return;
        };
        while self.reading < MOST_READS
            && let Some(folder) = self.waiting.pop_front()
        {
            self.reading += 1;
            let mut payload = json!({ "cwd": cwd });
            if !folder.is_empty() {
                payload["directoryPath"] = json!(folder);
            }
            let asked = cwd.clone();
            live::call(
                cx,
                "projects.listEntries",
                payload,
                move |this: &mut Self, answer, cx| {
                    this.reading -= 1;
                    if this.folder.as_ref().is_some_and(|held| held.cwd == asked) {
                        this.answered(&folder, answer, cx);
                    }
                    this.read_waiting(cx);
                },
            );
        }
    }

    fn answered(
        &mut self,
        folder: &str,
        answer: Result<serde_json::Value, crate::data::DataError>,
        cx: &mut Context<Self>,
    ) {
        let entries = answer.map(|reply| read_entries(&reply));
        match entries {
            Ok(Some((entries, _))) => {
                self.tree.read(folder, entries);
                if self.expand_all {
                    self.open_all(cx);
                }
            }
            other => {
                self.tree.loading.remove(folder);
                self.error = Some(match other {
                    Err(error) if folder.is_empty() => failure(&error),
                    _ => strings::FOLDER_FAILED.to_owned(),
                });
            }
        }
        self.lay_out(cx);
    }

    /// Reads every folder that is open again.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        let mut folders = self.tree.folders();
        if folders.is_empty() {
            folders.push(String::new());
        }
        for folder in folders {
            self.read(folder, cx);
        }
        if let Some(search) = &self.search {
            self.search_for(search.query.clone(), cx);
        }
        cx.notify();
    }

    fn search_for(&mut self, query: String, cx: &mut Context<Self>) {
        if query.is_empty() {
            self.search = None;
            self.lay_out(cx);
            return;
        }
        let Some(cwd) = self.folder.as_ref().map(|folder| folder.cwd.clone()) else {
            return;
        };
        let (found, truncated) = match self.search.take() {
            Some(search) => (search.found, search.truncated),
            None => (None, false),
        };
        let asked = query.clone();
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let _ = this.update(cx, |_, cx| {
                let payload = json!({ "cwd": cwd, "query": asked, "limit": MOST_MATCHES });
                live::call(
                    cx,
                    "projects.searchEntries",
                    payload,
                    move |this: &mut Self, answer, cx| {
                        let Some(search) = &mut this.search else {
                            return;
                        };
                        if search.query != asked {
                            return;
                        }
                        match answer.map(|reply| read_entries(&reply)) {
                            Ok(Some((found, truncated))) => {
                                search.found = Some(found);
                                search.truncated = truncated;
                                this.error = None;
                            }
                            Ok(None) => this.error = Some(strings::FOLDER_FAILED.to_owned()),
                            Err(error) => this.error = Some(failure(&error)),
                        }
                        this.lay_out(cx);
                    },
                );
            });
        });
        self.search = Some(Search {
            query,
            found,
            truncated,
            closed: HashSet::new(),
            _wait: wait,
        });
        cx.notify();
    }

    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let at = self
            .at
            .and_then(|at| Some(self.rows.get(at)?.entry.path.clone()));
        self.rows = match &self.search {
            Some(search) => search_rows(search.found.as_deref().unwrap_or(&[]), &search.closed),
            None => self.tree.rows(),
        };
        self.at = at.and_then(|path| self.rows.iter().position(|row| row.entry.path == path));
        let shown: HashSet<&str> = self.rows.iter().map(|row| row.entry.path.as_str()).collect();
        self.selected.retain(|path| shown.contains(path.as_str()));
        if self
            .anchor
            .as_deref()
            .is_some_and(|anchor| !shown.contains(anchor))
        {
            self.anchor = None;
        }
        cx.notify();
    }

    fn open_all(&mut self, cx: &mut Context<Self>) {
        for folder in self.tree.expandable() {
            self.tree.open.insert(folder.clone());
            if !self.tree.is_read(&folder) {
                self.read(folder, cx);
            }
        }
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        self.expand_all = !self.expand_all;
        if self.expand_all {
            self.open_all(cx);
        } else {
            self.tree.open.clear();
        }
        self.lay_out(cx);
    }

    pub(super) fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        self.at = Some(index);
        let path = row.entry.path;
        self.selected = vec![path.clone()];
        self.anchor = Some(path.clone());
        if !row.entry.is_folder {
            let tab = PanelTab::File { path, line: None };
            self.context
                .update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
            cx.notify();
            return;
        }
        if let Some(search) = &mut self.search {
            if !search.closed.remove(&path) {
                search.closed.insert(path);
            }
        } else if self.tree.open.remove(&path) {
            self.expand_all = false;
        } else {
            self.tree.open.insert(path.clone());
            self.read(path, cx);
        }
        self.lay_out(cx);
    }

    /// Selects a row the way a click with `Shift` or an additive modifier does. A plain click
    /// opens and selects only that row.
    pub(super) fn select_with(
        &mut self,
        index: usize,
        extend: bool,
        additive: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get(index).cloned() else {
            return;
        };
        let path = row.entry.path;
        if extend {
            let anchor = self
                .anchor
                .as_deref()
                .and_then(|anchor| self.rows.iter().position(|row| row.entry.path == anchor))
                .or(self.at);
            if let Some(anchor) = anchor {
                let (from, to) = if anchor <= index {
                    (anchor, index)
                } else {
                    (index, anchor)
                };
                self.selected = self.rows[from..=to]
                    .iter()
                    .map(|row| row.entry.path.clone())
                    .collect();
                self.at = Some(index);
                cx.notify();
                return;
            }
        }
        if additive {
            if let Some(at) = self
                .selected
                .iter()
                .position(|selected| selected == &path)
            {
                self.selected.remove(at);
            } else {
                self.selected.push(path.clone());
                if self.anchor.is_none() {
                    self.anchor = Some(path);
                }
            }
            self.at = Some(index);
            cx.notify();
            return;
        }
        self.activate(index, cx);
    }

    /// What a drag that starts on this row carries: the whole selection when the row is selected,
    /// otherwise only the row.
    pub(super) fn dragged_paths(&self, index: usize) -> Vec<String> {
        let Some(row) = self.rows.get(index) else {
            return Vec::new();
        };
        if self
            .selected
            .iter()
            .any(|path| path == &row.entry.path)
            && !self.selected.is_empty()
        {
            self.selected.clone()
        } else {
            vec![row.entry.path.clone()]
        }
    }

    fn clicked(&mut self, index: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        let modifiers = event.modifiers();
        self.select_with(
            index,
            modifiers.shift,
            modifiers.secondary(cx) || modifiers.control,
            cx,
        );
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search_for(String::new(), cx);
        window.focus(&self.focus, cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.secondary(cx) && !modifiers.shift && !modifiers.alt && keystroke.key == "f" {
            self.input.update(cx, |input, cx| input.focus(window, cx));
            cx.stop_propagation();
            return;
        }
        if keystroke.key == "escape" && self.search.is_some() {
            self.close_search(window, cx);
            cx.stop_propagation();
            return;
        }
        if !self.focus.is_focused(window) || modifiers.modified() {
            return;
        }
        let open = self.at.and_then(|at| self.rows.get(at)?.open);
        match (keystroke.key.as_str(), self.at) {
            ("enter" | "space", Some(at)) => self.activate(at, cx),
            ("left", Some(at)) if open == Some(true) => self.activate(at, cx),
            ("right", Some(at)) if open == Some(false) => self.activate(at, cx),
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
        let (Some(row), Some(folder)) = (self.rows.get(index), &self.folder) else {
            return div().into_any_element();
        };
        let shown = TreeRow {
            depth: row.depth,
            name: row.name.clone().into(),
            open: row.open,
            selected: self.selected.iter().any(|path| path == &row.entry.path),
            focused: self.at == Some(index),
            color: if row.entry.ignored {
                theme.colors.muted_foreground
            } else {
                theme.colors.foreground
            },
        };
        let (path, cwd) = (row.entry.path.clone(), folder.cwd.clone());
        let dragged = DraggedFile {
            paths: if self.selected.iter().any(|selected| selected == &path)
                && !self.selected.is_empty()
            {
                self.selected.clone()
            } else {
                vec![path.clone()]
            },
        };
        let (view, context) = (cx.entity(), self.context.clone());
        tree_row(("file", index), shown, theme)
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                this.clicked(index, event, cx)
            }))
            .on_drag(dragged, |dragged, _, _, cx| {
                cx.new(|_| dragged.clone())
            })
            .context_menu(move |menu, window, cx| {
                file_menu(menu, &path, &cwd, &view, &context, window, cx)
            })
            .into_any_element()
    }

    fn render_body(&self, theme: &Rc<Theme>, cx: &mut Context<Self>) -> AnyElement {
        if self.rows.is_empty() {
            if !is_connected(cx) {
                return message("files-empty", strings::NOT_CONNECTED, theme);
            }
            if !may(READ_FILES, cx) {
                return message("files-empty", strings::NO_PERMISSION, theme);
            }
            if self.folder.is_none() {
                return message("files-empty", strings::NO_PROJECT, theme);
            }
            let waits = match &self.search {
                Some(search) => search.found.is_none(),
                None => !self.tree.is_read(""),
            };
            return match (&self.error, waits) {
                (Some(_), _) => div().into_any_element(),
                (None, true) => status("files-loading", strings::LOADING, px(4.), theme),
                // An empty folder is an empty tree; only a search says that it found nothing.
                (None, false) if self.search.is_some() => {
                    status("files-empty", strings::NO_MATCHES, px(16.), theme)
                }
                (None, false) => div().into_any_element(),
            };
        }
        let theme = Rc::clone(theme);
        div()
            .relative()
            .size_full()
            .child(
                uniform_list(
                    "file-rows",
                    self.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.row(index, &theme, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .px_4()
                .size_full(),
            )
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }
}

/// A line under the search field that says what the tree is waiting for or lacks.
fn status(id: &'static str, text: &'static str, py: Pixels, theme: &Theme) -> AnyElement {
    div()
        .id(id)
        .px_3()
        .py(py)
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(text)
        .into_any_element()
}

impl Render for FileExplorer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Rc::new(Theme::installed(cx).clone());
        let truncated = self.search.as_ref().is_some_and(|search| search.truncated);
        let body = self.render_body(&theme, cx);
        div()
            .id("files")
            .role(Role::Tree)
            .aria_label(
                self.folder
                    .as_ref()
                    .map_or_else(SharedString::default, |it| {
                        SharedString::from(it.project.clone())
                    }),
            )
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .child(
                toolbar(&theme, window)
                    .px_2()
                    .when(!is_sheet(window), |bar| bar.h(px(36.)).mb_1())
                    .child(
                        tool_button(
                            "files-refresh",
                            IconName::RefreshCw,
                            strings::REFRESH,
                            false,
                        )
                        .loading(!self.tree.loading.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            InputField::new("files-search", self.input.clone())
                                .size(InputSize::Sm)
                                .aria_label(strings::SEARCH),
                        ),
                    )
                    .children(self.rows.iter().any(|row| row.open.is_some()).then(|| {
                        tool_button(
                            "files-fold",
                            Icon::new(if self.expand_all {
                                AssetIcon::ChevronsDownUp
                            } else {
                                AssetIcon::ChevronsUpDown
                            }),
                            if self.expand_all {
                                strings::COLLAPSE_ALL
                            } else {
                                strings::EXPAND_ALL
                            },
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx)))
                    })),
            )
            .when_some(self.error.clone(), |panel, error| {
                panel.child(
                    div()
                        .id("files-error")
                        .role(Role::Button)
                        .tab_index(0)
                        .flex_none()
                        .p_4()
                        .text_xs()
                        .text_color(theme.colors.destructive)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                        .child(strings::RETRY.replace("{error}", &error)),
                )
            })
            .when(truncated, |panel| {
                panel.child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(strings::MORE_MATCHES),
                )
            })
            .child(div().flex_1().min_h_0().w_full().child(body))
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::TestAppContext;
    use ortres_client::connection::RpcError;
    use serde_json::{Value, json};

    use super::*;
    use crate::screens::thread::panel::tests::open_panel;

    fn accept(_: &str, _: &Value) -> Result<Value, RpcError> {
        Ok(json!({"entries": [], "truncated": false}))
    }

    #[gpui_kit::test]
    fn reads_the_tree_again_after_the_agent_writes(cx: &mut TestAppContext) {
        let opened = open_panel(None, accept, cx);
        let context = opened.context.clone();
        let explorer = cx
            .update_window(opened.window, |_, window, cx| {
                cx.new(|cx| FileExplorer::new(context, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        let reads = |opened: &crate::screens::thread::panel::tests::Opened| {
            let calls = opened.server.calls.lock().unwrap();
            let reads = calls.iter().filter(|call| call.0 == "projects.listEntries");
            reads.count()
        };
        let step = |id: &str| Some((Some(id.to_owned()), None));
        explorer.update(cx, |explorer, cx| {
            explorer.show_recorded(&[("", json!({"entries": []}))], cx);
        });
        let before = reads(&opened);
        for (mark, expected) in [("a", 1), ("a", 1), ("b", 2)] {
            explorer.update(cx, |explorer, cx| explorer.note_written(step(mark), cx));
            cx.run_until_parked();
            assert_eq!(reads(&opened) - before, expected, "after {mark}");
        }
    }
}
