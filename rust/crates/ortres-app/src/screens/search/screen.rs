//! The two dialogs (`ProjectContentSearchDialog.tsx` and `ProjectFilePicker.tsx`) on the model of
//! this folder, and the calls that answer it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::input::{Enter, Escape, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    ActiveProjectTarget, ContentMatch, ContentOption, ContentStatus, MatchRange, OnAction,
    ProjectEntry, ProjectEntryKind, ProjectFilePickerMatch, SearchAction, SearchKey, SearchMode,
    SearchModel, copy, format_count, fuzzy_text_parts, highlighted_line_segments,
    split_content_path,
};
use crate::live;
use crate::screens::thread::panel::shared::failure;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField, InputSize};

/// `PROJECT_PATH_SEARCH_DEBOUNCE_MS` and `PROJECT_CONTENT_SEARCH_DEBOUNCE_MS`.
const SEARCH_AFTER: Duration = Duration::from_millis(120);
/// The first index of a large project can outlast one request.
const SCAN_AGAIN_AFTER: Duration = Duration::from_secs(30);
const SCAN_TIMED_OUT: &str = "search_index_scan_timed_out";
const CONTENT_LIMIT: u64 = 500;
const MOST_QUERY: usize = 256;
const ROW: Pixels = px(36.);
const MOST_ROWS_SHOWN: usize = 11;

/// What the shell does for a search that stands over a page.
#[derive(Clone, Debug, PartialEq)]
pub enum SearchEvent {
    Closed,
    Open { path: String, line: Option<u32> },
}

/// A row of the content results.
enum ContentRow {
    File(String, usize),
    Match(usize, ContentMatch),
}

pub struct SearchScreen {
    theme: Theme,
    model: SearchModel,
    on_action: OnAction,
    focus: FocusHandle,
    input: Option<(SearchMode, Entity<InputState>, Subscription)>,
    /// The actions the model asked for and the server has not been asked yet; `None` for
    /// recorded data.
    queue: Option<Arc<Mutex<Vec<SearchAction>>>>,
    asked: u64,
    request: Option<Task<()>>,
    rows: Vec<ContentRow>,
    files: Vec<ProjectFilePickerMatch>,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<SearchEvent> for SearchScreen {}

impl SearchScreen {
    pub fn new(theme: Theme, model: SearchModel, on_action: OnAction, focus: FocusHandle) -> Self {
        Self {
            theme,
            model,
            on_action,
            focus,
            input: None,
            queue: None,
            asked: 0,
            request: None,
            rows: Vec::new(),
            files: Vec::new(),
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// The dialog on the connected server, for the project of `target`.
    pub fn live(
        theme: Theme,
        mode: SearchMode,
        target: Option<ActiveProjectTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        let queue = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&queue);
        let on_action: OnAction = Arc::new(move |action| {
            if let Ok(mut queue) = sink.lock() {
                queue.push(action);
            }
        });
        let mut model = SearchModel::from_fixture(&Value::Null);
        model.mode = mode.clone();
        model.content.can_read_files = target.as_ref().is_some_and(|it| it.filesystem_read);
        model.target = target;
        // The picker lists the project's files before anything is typed.
        if mode == SearchMode::Files && model.target.as_ref().is_some_and(|it| it.filesystem_read) {
            model.files_set_query(String::new(), &on_action);
        } else if mode == SearchMode::Files && model.target.is_some() {
            model.files.error = Some(copy::CANNOT_READ_HOST_FILES.to_owned());
        }
        let mut screen = Self::new(theme, model, on_action, cx.focus_handle());
        screen.queue = Some(queue);
        screen.perform(cx);
        screen
    }

    pub fn model(&self) -> &SearchModel {
        &self.model
    }

    pub fn focus(&self) -> &FocusHandle {
        &self.focus
    }

    fn perform(&mut self, cx: &mut Context<Self>) {
        let Some(queue) = &self.queue else {
            return;
        };
        let actions = queue
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        let mut closed = false;
        for action in actions {
            match action {
                SearchAction::SearchContent {
                    cwd,
                    query,
                    case_sensitive,
                    whole_word,
                    use_regex,
                    ..
                } => {
                    if query.encode_utf16().count() > MOST_QUERY {
                        let error = copy::QUERY_TOO_LONG.replace("{count}", "256");
                        self.asked += 1;
                        self.model.content.apply_result(
                            Vec::new(),
                            false,
                            false,
                            Some(error),
                            false,
                        );
                        continue;
                    }
                    let payload = json!({
                        "cwd": cwd,
                        "query": query,
                        "limit": CONTENT_LIMIT,
                        "caseSensitive": case_sensitive,
                        "wholeWord": whole_word,
                        "useRegex": use_regex,
                    });
                    self.ask("projects.searchContents", payload, SEARCH_AFTER, cx);
                }
                SearchAction::SearchFiles {
                    cwd, query, limit, ..
                } => {
                    let query: String = query.trim().chars().take(MOST_QUERY).collect();
                    let wait = if query.is_empty() {
                        Duration::ZERO
                    } else {
                        SEARCH_AFTER
                    };
                    let payload =
                        json!({ "cwd": cwd, "query": query, "limit": limit, "kind": "file" });
                    self.ask("projects.searchEntries", payload, wait, cx);
                }
                SearchAction::OpenFile {
                    path, line_number, ..
                } => {
                    closed = false;
                    cx.emit(SearchEvent::Open {
                        path,
                        line: line_number,
                    });
                }
                SearchAction::Close | SearchAction::Back => closed = true,
            }
        }
        if closed {
            cx.emit(SearchEvent::Closed);
        }
    }

    /// Asks after `wait`; only the answer to the last question counts.
    fn ask(
        &mut self,
        method: &'static str,
        payload: Value,
        wait: Duration,
        cx: &mut Context<Self>,
    ) {
        self.asked += 1;
        let asked = self.asked;
        self.request = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |_, cx| {
                let sent = payload.clone();
                live::call(cx, method, sent, move |this: &mut Self, answer, cx| {
                    if this.asked != asked {
                        return;
                    }
                    let answer = answer.map_err(|error| failure(&error));
                    let timed_out = answer
                        .as_ref()
                        .is_err_and(|error| error.contains(SCAN_TIMED_OUT));
                    this.apply(&payload, answer);
                    if timed_out {
                        this.ask(method, payload, SCAN_AGAIN_AFTER, cx);
                    }
                    cx.notify();
                });
            });
        }));
    }

    fn apply(&mut self, asked: &Value, answer: Result<Value, String>) {
        let files = asked.get("kind").is_some();
        match answer {
            Ok(value) if files => {
                let query = asked["query"].as_str().unwrap_or_default().to_owned();
                self.model
                    .files
                    .apply_result(entries(&value), query, false, None);
            }
            Ok(value) => {
                let invalid =
                    asked["useRegex"] == true && value.get("regexFallbackError").is_some();
                let truncated = value["truncated"] == true;
                self.model
                    .content
                    .apply_result(matches(&value), truncated, invalid, None, false);
            }
            Err(error) if files => {
                self.model
                    .files
                    .apply_result(Vec::new(), String::new(), false, Some(error));
            }
            Err(error) => {
                self.model
                    .content
                    .apply_result(Vec::new(), false, false, Some(error), false);
            }
        }
    }

    /// The box of the dialog shown, which holds the keyboard.
    fn follow_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mode = self.model.mode.clone();
        if mode == SearchMode::Command || self.input.as_ref().is_some_and(|it| it.0 == mode) {
            return;
        }
        let (placeholder, value) = if mode == SearchMode::Files {
            (
                self.model.files_placeholder().to_owned(),
                self.model.files.query.clone(),
            )
        } else {
            (
                self.model.content_placeholder(),
                self.model.content.query.clone(),
            )
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(value)
        });
        let typed = cx.subscribe(&input, |this, input, event, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let value = input.read(cx).value().to_string();
            let on_action = Arc::clone(&this.on_action);
            if this.model.mode == SearchMode::Files {
                if value != this.model.files.query && this.may_read() {
                    this.model.files_set_query(value, &on_action);
                }
            } else if value != this.model.content.query {
                // What is still on its way answers the query before this one.
                this.asked += 1;
                this.model.content_set_query(value, &on_action);
            }
            this.perform(cx);
            cx.notify();
        });
        if self.queue.is_some() {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.input = Some((mode, input, typed));
    }

    fn may_read(&self) -> bool {
        self.model
            .target
            .as_ref()
            .is_some_and(|target| target.filesystem_read)
    }

    fn key(&mut self, key: SearchKey, cx: &mut Context<Self>) {
        let on_action = Arc::clone(&self.on_action);
        if self.model.handle_key(key, false, false, &on_action) {
            cx.stop_propagation();
            self.reveal();
            self.perform(cx);
            cx.notify();
        }
    }

    /// Brings the selected row into view.
    fn reveal(&mut self) {
        let row = if self.model.mode == SearchMode::Files {
            self.model.files_highlighted_index()
        } else {
            self.lay_out();
            let selected = self.model.content.selected_index;
            self.rows
                .iter()
                .position(|row| matches!(row, ContentRow::Match(at, _) if *at == selected))
        };
        if let Some(row) = row {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// The rows the list draws from, once per change.
    fn lay_out(&mut self) {
        self.rows.clear();
        self.files.clear();
        if self.model.mode == SearchMode::Files {
            self.files = self.model.files_visible_items();
            return;
        }
        for group in self.model.content_groups() {
            self.rows
                .push(ContentRow::File(group.path, group.matches.len()));
            self.rows.extend(
                group
                    .matches
                    .into_iter()
                    .map(|(at, matched)| ContentRow::Match(at, matched)),
            );
        }
    }

    fn option(
        &self,
        id: &'static str,
        glyph: &'static str,
        label: &'static str,
        active: bool,
        option: ContentOption,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(glyph)
            .variant(if active {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::GhostMuted
            })
            .size(ButtonSize::Xs)
            .tooltip(label)
            .aria_label(label)
            .disabled(!self.model.content.can_read_files)
            .on_click(cx.listener(move |this, _, _, cx| {
                let on_action = Arc::clone(&this.on_action);
                this.asked += 1;
                if this.model.toggle_content_option(option, &on_action) {
                    this.perform(cx);
                    cx.notify();
                }
            }))
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let colors = self.theme.colors;
        let files = self.model.mode == SearchMode::Files;
        let label = if files {
            self.model.files_aria_label().to_owned()
        } else {
            self.model.content_aria_label()
        };
        let disabled = !self.may_read();
        let field = self.input.as_ref().map(|(_, input, _)| {
            InputField::new("search-query", input.clone())
                .size(InputSize::Sm)
                .disabled(disabled)
                .aria_label(label)
        });
        let options = (!files && self.model.target.is_some()).then(|| {
            let content = &self.model.content;
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(self.option(
                    "content-option-case",
                    "Aa",
                    copy::MATCH_CASE,
                    content.case_sensitive,
                    ContentOption::CaseSensitive,
                    cx,
                ))
                .child(self.option(
                    "content-option-word",
                    "ab",
                    copy::MATCH_WHOLE_WORD,
                    content.whole_word,
                    ContentOption::WholeWord,
                    cx,
                ))
                .child(self.option(
                    "content-option-regex",
                    ".*",
                    copy::USE_REGULAR_EXPRESSION,
                    content.use_regex,
                    ContentOption::UseRegex,
                    cx,
                ))
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(colors.border)
            .child(div().flex_1().min_w_0().children(field))
            .children(options)
    }

    fn status(&self) -> Option<Div> {
        let colors = self.theme.colors;
        let (text, destructive) = match self.model.content.status()? {
            ContentStatus::Searching => (copy::SEARCHING.to_owned(), false),
            ContentStatus::Error(error) => (error, true),
            ContentStatus::InvalidRegex => (copy::INVALID_REGULAR_EXPRESSION.to_owned(), true),
            ContentStatus::Truncated { results, files } => (
                copy::RESULTS_TRUNCATED
                    .replace("{results}", &format_count(results))
                    .replace("{files}", &format_count(files)),
                false,
            ),
            ContentStatus::Results { results, files } => (
                copy::RESULTS_COUNT
                    .replace("{results}", &format_count(results))
                    .replace("{files}", &format_count(files)),
                false,
            ),
        };
        Some(
            div()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(colors.border)
                .text_size(self.theme.typography.text_2xs)
                .text_color(if destructive {
                    colors.destructive
                } else {
                    colors.muted_foreground
                })
                .child(text),
        )
    }

    fn message(&self, text: impl Into<SharedString>) -> AnyElement {
        div()
            .px_6()
            .py_10()
            .flex()
            .justify_center()
            .text_color(self.theme.colors.muted_foreground)
            .child(text.into())
            .into_any_element()
    }

    fn list(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let rows = uniform_list(
            "search-rows",
            count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                // The end of what is laid out is in view: lay out more.
                if range.end >= count {
                    let more = if this.model.mode == SearchMode::Files {
                        this.model.files_has_more()
                    } else {
                        this.model.content_has_more()
                    };
                    if more {
                        let page = cx.weak_entity();
                        cx.defer(move |cx| {
                            let _ = page.update(cx, |this, cx| {
                                if this.model.mode == SearchMode::Files {
                                    this.model.files_load_more();
                                } else {
                                    this.model.content_load_more();
                                }
                                cx.notify();
                            });
                        });
                    }
                }
                range.map(|at| this.row(at, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        div()
            .relative()
            .h(ROW * count.min(MOST_ROWS_SHOWN) as f32)
            .px_2()
            .child(rows)
            .vertical_scrollbar(&self.scroll)
            .into_any_element()
    }

    fn row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        if self.model.mode == SearchMode::Files {
            self.file_row(at, cx)
        } else {
            self.content_row(at, cx)
        }
    }

    fn content_row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        match self.rows.get(at) {
            None => div().into_any_element(),
            Some(ContentRow::File(path, count)) => {
                let (name, directory) = split_content_path(path);
                div()
                    .h(ROW)
                    .flex()
                    .items_end()
                    .gap_2()
                    .px_2()
                    .pb_1()
                    .text_size(theme.typography.text_2xs)
                    .child(div().flex_shrink_0().child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.muted_foreground)
                            .child(directory),
                    )
                    .child(
                        div()
                            .px_1()
                            .rounded(theme.sizes.radius_sm)
                            .bg(colors.muted)
                            .text_color(colors.muted_foreground)
                            .child(count.to_string()),
                    )
                    .into_any_element()
            }
            Some(ContentRow::Match(index, matched)) => {
                let index = *index;
                let selected = index == self.model.content.selected_index;
                let segments =
                    highlighted_line_segments(&matched.line_content, &matched.match_ranges);
                div()
                    .id(("content-row", index))
                    .h(ROW)
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .rounded(theme.sizes.radius_sm)
                    .cursor_pointer()
                    .font_family(theme.typography.mono_stack.clone())
                    .text_size(theme.typography.code_size)
                    .when(selected, |row| row.bg(colors.accent))
                    .when(!self.model.content.can_open_matches(), |row| {
                        row.text_color(colors.muted_foreground)
                    })
                    .child(
                        div()
                            .w(px(40.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_color(colors.muted_foreground)
                            .child(matched.line_number.to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .children(segments.into_iter().map(|segment| {
                                div()
                                    .flex_shrink_0()
                                    .when(segment.is_match, |it| it.bg(colors.warning.opacity(0.3)))
                                    .child(segment.content)
                            })),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let on_action = Arc::clone(&this.on_action);
                        this.model.content_select(index);
                        this.model.content_open_selected(&on_action);
                        this.perform(cx);
                        cx.notify();
                    }))
                    .into_any_element()
            }
        }
    }

    fn file_row(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        let colors = theme.colors;
        let Some(item) = self.files.get(at) else {
            return div().into_any_element();
        };
        let active = self.model.files_highlighted_index() == Some(at);
        let marked = self.model.files.has_matched_query();
        let text = |value: &str, indices: &[usize], color: Hsla| {
            let parts = fuzzy_text_parts(value, indices, marked);
            div()
                .flex()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_color(color)
                .children(parts.into_iter().map(|(text, matched)| {
                    div()
                        .flex_shrink_0()
                        .when(matched, |it| {
                            it.text_color(colors.foreground)
                                .font_weight(FontWeight::BOLD)
                        })
                        .child(text)
                }))
        };
        let path = item.path.clone();
        div()
            .id(("file-row", at))
            .h(ROW)
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .rounded(theme.sizes.radius_sm)
            .cursor_pointer()
            .when(active, |row| row.bg(colors.accent))
            .child(text(
                &item.name,
                &item.name_match_indices,
                colors.popover_foreground,
            ))
            .child(
                text(
                    &item.path,
                    &item.path_match_indices,
                    colors.muted_foreground,
                )
                .flex_1()
                .min_w_0()
                .text_size(theme.typography.text_2xs),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let on_action = Arc::clone(&this.on_action);
                this.model.files_execute_path(&path, &on_action);
                this.perform(cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = &self.model.target else {
            return self.message(copy::OPEN_PROJECT_TO_SEARCH);
        };
        if self.model.mode == SearchMode::Files {
            if self.files.is_empty() {
                return self.message(self.model.files_empty_message());
            }
            return div()
                .child(
                    div()
                        .px_4()
                        .pt_2()
                        .text_size(self.theme.typography.text_2xs)
                        .text_color(self.theme.colors.muted_foreground)
                        .child(target.project_name.clone()),
                )
                .child(self.list(self.files.len(), cx))
                .into_any_element();
        }
        if self.model.content.matches.is_empty() {
            return self.message(self.model.content_empty_message());
        }
        self.list(self.rows.len(), cx)
    }

    fn dialog(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.lay_out();
        let colors = self.theme.colors;
        let status = (self.model.mode == SearchMode::Content)
            .then(|| self.status())
            .flatten();
        let footer = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(colors.border)
            .text_size(self.theme.typography.text_2xs)
            .text_color(colors.muted_foreground)
            .child(format!("↑↓ {}", copy::NAVIGATE))
            .child(format!("{} {}", copy::ENTER, copy::OPEN_FILE))
            .child(format!("{} {}", copy::ESC, copy::BACK));
        div()
            .id("search-dialog")
            .role(Role::Dialog)
            .w_full()
            .max_w(px(680.))
            .flex()
            .flex_col()
            .rounded(self.theme.sizes.radius_xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .occlude()
            .child(self.header(cx))
            .children(status)
            .child(self.body(cx))
            .child(footer)
    }
}

impl Render for SearchScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_input(window, cx);
        let dialog =
            (self.model.open && self.model.mode != SearchMode::Command).then(|| self.dialog(cx));
        let colors = self.theme.colors;
        let live = self.queue.is_some();
        div()
            .id("search-screen")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(72.))
            .px_6()
            // Over a page it dims the page; a press outside the dialog closes it.
            .map(|root| {
                if live {
                    root.bg(gpui_kit::black().opacity(0.32))
                        .occlude()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(SearchEvent::Closed)))
                } else {
                    root.bg(colors.background)
                }
            })
            .text_color(colors.foreground)
            .text_size(self.theme.typography.interface_size)
            .track_focus(&self.focus)
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                this.key(SearchKey::ArrowUp, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                this.key(SearchKey::ArrowDown, cx);
            }))
            .capture_action(cx.listener(|this, _: &Enter, _, cx| {
                this.key(SearchKey::Enter, cx);
            }))
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                this.key(SearchKey::Escape, cx);
            }))
            .children(dialog.map(|dialog| {
                // A press inside the dialog is not a press outside it.
                div()
                    .id("search-dialog-space")
                    .w_full()
                    .flex()
                    .justify_center()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(dialog)
            }))
    }
}

fn entries(value: &Value) -> Vec<ProjectEntry> {
    let entries = value["entries"].as_array().into_iter().flatten();
    entries
        .filter_map(|entry| {
            Some(ProjectEntry {
                path: entry["path"].as_str()?.to_owned(),
                kind: if entry["kind"] == "directory" {
                    ProjectEntryKind::Directory
                } else {
                    ProjectEntryKind::File
                },
            })
        })
        .collect()
}

fn matches(value: &Value) -> Vec<ContentMatch> {
    let matches = value["matches"].as_array().into_iter().flatten();
    matches
        .filter_map(|matched| {
            let ranges = matched["matchRanges"].as_array().into_iter().flatten();
            Some(ContentMatch {
                path: matched["path"].as_str()?.to_owned(),
                line_number: matched["lineNumber"].as_u64()?.try_into().ok()?,
                line_content: matched["lineContent"].as_str()?.to_owned(),
                match_ranges: ranges
                    .filter_map(|range| {
                        Some(MatchRange {
                            start: range["start"].as_u64()?.try_into().ok()?,
                            end: range["end"].as_u64()?.try_into().ok()?,
                        })
                    })
                    .collect(),
            })
        })
        .collect()
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: SearchModel,
    on_action: OnAction,
) -> Task<Result<(AnyWindowHandle, Entity<SearchScreen>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(900.), px(760.)),
        })),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        let screen =
            cx.new(move |cx| SearchScreen::new(theme, model, on_action, cx.focus_handle()));
        let focus = screen.read(cx).focus.clone();
        window.focus(&focus, cx);
        screen
    })
}
