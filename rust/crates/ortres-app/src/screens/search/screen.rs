//! The two dialogs (`ProjectContentSearchDialog.tsx` and `ProjectFilePicker.tsx`) on the model of
//! this folder, and the calls that answer it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar};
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
use crate::ui::{Spinner, SpinnerSize, Tooltip};

/// `PROJECT_PATH_SEARCH_DEBOUNCE_MS` and `PROJECT_CONTENT_SEARCH_DEBOUNCE_MS`.
const SEARCH_AFTER: Duration = Duration::from_millis(120);
/// The first index of a large project can outlast one request.
const SCAN_AGAIN_AFTER: Duration = Duration::from_secs(30);
const SCAN_TIMED_OUT: &str = "search_index_scan_timed_out";
const CONTENT_LIMIT: u64 = 500;
const MOST_QUERY: usize = 256;
/// `h-105` and `max-w-xl` of the web's command dialog.
const DIALOG_HEIGHT: Pixels = px(420.);
const DIALOG_WIDTH: Pixels = px(576.);
const FILE_ROW: Pixels = px(44.);
/// The room a file list has in a dialog of its greatest height.
const FILE_LIST_HEIGHT: Pixels = px(289.);

/// What the shell does for a search that stands over a page.
#[derive(Clone, Debug, PartialEq)]
pub enum SearchEvent {
    Closed,
    /// Back to the palette it belongs to.
    Back,
    Open {
        path: String,
        line: Option<u32>,
    },
}

/// A row of the content results.
enum ContentRow {
    File(String, usize),
    /// The space under a file's lines.
    Gap,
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
    list: ListState,
    /// The question and the number of rows the list was last told of.
    listed: (u64, usize),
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
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            listed: (0, 0),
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
                SearchAction::Close => closed = true,
                SearchAction::Back => cx.emit(SearchEvent::Back),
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
        if self.model.mode == SearchMode::Files {
            if let Some(row) = self.model.files_highlighted_index() {
                self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            }
            return;
        }
        self.lay_out();
        let selected = self.model.content.selected_index;
        let row = self
            .rows
            .iter()
            .position(|row| matches!(row, ContentRow::Match(at, _) if *at == selected));
        if let Some(row) = row {
            self.list.scroll_to_reveal_item(row);
        }
    }

    /// The rows the lists draw from, once per change.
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
            self.rows.push(ContentRow::Gap);
        }
        let now = (self.asked, self.rows.len());
        if self.listed != now {
            // Another question starts at the top; more of the same one stays where it is.
            if self.listed.0 == now.0 && now.1 > self.listed.1 {
                let old = self.listed.1;
                self.list.splice(old..old, now.1 - old);
            } else {
                self.list.reset(now.1);
            }
            self.listed = now;
        }
    }

    /// A toggle of the group beside the box (`SearchOptionButton`).
    fn option(
        &self,
        id: &'static str,
        glyph: &'static str,
        label: &'static str,
        active: bool,
        option: ContentOption,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = &self.theme;
        let colors = theme.colors;
        let disabled = !self.model.content.can_read_files;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .aria_selected(active)
            .h_6()
            .px_2p5()
            .flex()
            .items_center()
            .rounded(theme.sizes.radius_md)
            .font_family(theme.typography.code_font_family.clone())
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .when(active, |it| {
                it.bg(colors.background)
                    .text_color(colors.foreground)
                    .shadow_sm()
            })
            .when(!active, |it| it.text_color(colors.muted_foreground))
            .when(disabled, |it| it.opacity(0.64))
            .when(!disabled, |it| {
                it.tab_index(0)
                    .cursor_pointer()
                    .focus_visible(move |style| style.bg(colors.accent))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let on_action = Arc::clone(&this.on_action);
                        this.asked += 1;
                        if this.model.toggle_content_option(option, &on_action) {
                            this.perform(cx);
                            cx.notify();
                        }
                    }))
            })
            .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
            .child(div().when(glyph == "ab", |it| it.underline()).child(glyph))
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let files = self.model.mode == SearchMode::Files;
        let label = if files {
            self.model.files_aria_label().to_owned()
        } else {
            self.model.content_aria_label()
        };
        let disabled = !self.may_read();
        let field = self.input.as_ref().map(|(_, input, _)| {
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .disabled(disabled)
                .aria_label(label)
                .prefix(
                    Icon::new(IconName::Search)
                        .size_4()
                        .text_color(colors.icon_muted),
                )
        });
        let options = (!files && self.model.target.is_some()).then(|| {
            let content = &self.model.content;
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_0p5()
                .p_0p5()
                .rounded(theme.sizes.radius_lg)
                .border_1()
                .border_color(colors.border)
                .bg(colors.muted.opacity(0.3))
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
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_9()
                    .flex()
                    .items_center()
                    .children(field),
            )
            .children(options)
    }

    /// The line under the box that counts what was found.
    fn status(&self) -> Option<Div> {
        let colors = self.theme.colors;
        let status = self.model.content.status()?;
        let searching = status == ContentStatus::Searching;
        let (text, destructive) = match status {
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
                .h_9()
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .border_b_1()
                .border_color(colors.border)
                .text_xs()
                .text_color(if destructive {
                    colors.destructive
                } else {
                    colors.muted_foreground
                })
                .when(searching, |line| {
                    line.child(Spinner::new("search-pending").size(SpinnerSize::Sm))
                })
                .child(text),
        )
    }

    /// Nothing to list: centred in the room left (content), or above the footer (files).
    fn message(&self, text: impl Into<SharedString>) -> AnyElement {
        let message = div()
            .flex()
            .justify_center()
            .items_center()
            .px_6()
            .text_center()
            .text_sm()
            .text_color(self.theme.colors.muted_foreground)
            .child(crate::ui::centered_words(text));
        if self.model.mode == SearchMode::Files {
            message.py_10().into_any_element()
        } else {
            message.flex_1().into_any_element()
        }
    }

    fn load_more(&self, cx: &mut Context<Self>) {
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
        // The end of what is laid out is in view: lay out more.
        if at + 1 >= self.rows.len() && self.model.content_has_more() {
            self.load_more(cx);
        }
        match self.rows.get(at) {
            None => div().into_any_element(),
            Some(ContentRow::Gap) => div().h_2().into_any_element(),
            Some(ContentRow::File(path, count)) => {
                let (name, directory) = split_content_path(path);
                div()
                    .h_8()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .text_xs()
                    .child(
                        Icon::new(IconName::File)
                            .size_3p5()
                            .text_color(colors.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.foreground)
                            .child(name),
                    )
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
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded_full()
                            .bg(colors.muted)
                            .text_size(theme.typography.text_3xs)
                            .text_color(colors.muted_foreground)
                            .child(count.to_string()),
                    )
                    .into_any_element()
            }
            Some(ContentRow::Match(index, matched)) => {
                let index = *index;
                let selected = index == self.model.content.selected_index;
                let openable = self.model.content.can_open_matches();
                let segments =
                    highlighted_line_segments(&matched.line_content, &matched.match_ranges);
                div()
                    .id(("content-row", index))
                    .role(Role::ListBoxOption)
                    .aria_label(matched.line_content.clone())
                    .aria_selected(selected)
                    .h_7()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .font_family(theme.typography.code_font_family.clone())
                    .text_xs()
                    .when(selected, |row| {
                        row.bg(colors.accent).text_color(colors.accent_foreground)
                    })
                    .when(openable, |row| {
                        row.cursor_pointer()
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if this.model.content.selected_index != index {
                                    this.model.content_select(index);
                                    cx.notify();
                                }
                            }))
                    })
                    .child(
                        div()
                            .w_10()
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_color(colors.muted_foreground.opacity(0.7))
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
        // What matched stands out from the rest once something was typed.
        let text = |value: &str, indices: &[usize], color: Hsla| {
            let parts = fuzzy_text_parts(value, indices, marked);
            div()
                .flex()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_color(if marked {
                    colors.muted_foreground
                } else {
                    color
                })
                .children(parts.into_iter().map(|(text, matched)| {
                    div()
                        .flex_shrink_0()
                        .when(matched, |it| {
                            it.text_color(colors.foreground)
                                .font_weight(FontWeight::SEMIBOLD)
                        })
                        .child(text)
                }))
        };
        let path = item.path.clone();
        let hovered = item.path.clone();
        div()
            .id(("file-row", at))
            .role(Role::ListBoxOption)
            .aria_label(item.path.clone())
            .aria_selected(active)
            .h(FILE_ROW)
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .rounded(theme.sizes.radius_sm)
            .cursor_pointer()
            .when(active, |row| row.bg(colors.accent))
            .child(
                Icon::new(IconName::File)
                    .size_4()
                    .flex_shrink_0()
                    .text_color(colors.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(text(&item.name, &item.name_match_indices, colors.foreground).text_sm())
                    .child(
                        text(
                            &item.path,
                            &item.path_match_indices,
                            colors.muted_foreground.opacity(0.7),
                        )
                        .text_xs(),
                    ),
            )
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.model.files_highlighted_index() != Some(at) {
                    this.model.files_highlight(&hovered);
                    cx.notify();
                }
            }))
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
            let count = self.files.len();
            let rows = uniform_list(
                "search-files",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    if range.end >= count && this.model.files_has_more() {
                        this.load_more(cx);
                    }
                    range.map(|at| this.row(at, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full();
            return div()
                .p_2()
                .child(
                    div()
                        .px_2()
                        .py_1p5()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(self.theme.colors.muted_foreground)
                        .child(target.project_name.clone()),
                )
                .child(
                    div()
                        .relative()
                        .h((FILE_ROW * count as f32).min(FILE_LIST_HEIGHT))
                        .child(rows)
                        .vertical_scrollbar(&self.scroll),
                )
                .into_any_element();
        }
        if self.model.content.matches.is_empty() {
            return self.message(self.model.content_empty_message());
        }
        let rows = list(
            self.list.clone(),
            cx.processor(|this, at: usize, _, cx| this.row(at, cx)),
        )
        .size_full()
        .min_h(crate::ui::LEAST_LIST_HEIGHT);
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .py_2()
            .child(rows)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .child(Scrollbar::vertical(&self.list).id("search-scrollbar")),
            )
            .into_any_element()
    }

    /// The keys, as `CommandPaletteContent` names them.
    fn footer(&self) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let radius = theme.sizes.radius_sm;
        let kbd = move || {
            div()
                .h_5()
                .min_w_5()
                .px_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius)
                .bg(colors.foreground.opacity(0.08))
                .text_xs()
                .text_color(colors.foreground)
        };
        let arrow = |icon: IconName| kbd().child(Icon::new(icon).size_3());
        let group = || div().flex().items_center().gap_1();
        div()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_3()
            .px_4()
            .py_2p5()
            .rounded_b(theme.sizes.radius_2xl)
            .border_t_1()
            .border_color(colors.foreground.opacity(0.07))
            .bg(colors.foreground.opacity(0.025))
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.muted_foreground)
            .child(
                group()
                    .child(arrow(IconName::ArrowUp))
                    .child(arrow(IconName::ArrowDown))
                    .child(copy::NAVIGATE),
            )
            .child(
                group()
                    .child(kbd().child(copy::ENTER))
                    .child(copy::OPEN_FILE),
            )
            .child(group().child(kbd().child(copy::ESC)).child(copy::BACK))
    }

    fn dialog(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.lay_out();
        let colors = self.theme.colors;
        let content = self.model.mode == SearchMode::Content;
        let status = content.then(|| self.status()).flatten();
        div()
            .id("search-dialog")
            .role(Role::Dialog)
            .w_full()
            .max_w(DIALOG_WIDTH)
            // The content search keeps its height; the file picker grows up to it.
            .map(|it| {
                if content {
                    it.h(DIALOG_HEIGHT)
                } else {
                    it.max_h(DIALOG_HEIGHT)
                }
            })
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(self.theme.sizes.radius_2xl)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .shadow_lg()
            .occlude()
            .child(self.header(cx))
            .children(status)
            .child(self.body(cx))
            .child(self.footer())
    }
}

impl Render for SearchScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_input(window, cx);
        let dialog =
            (self.model.open && self.model.mode != SearchMode::Command).then(|| self.dialog(cx));
        let colors = self.theme.colors;
        let live = self.queue.is_some();
        // `pt-[10vh]` of the web's dialog viewport.
        let top = window.viewport_size().height * 0.1;
        div()
            .id("search-screen")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(top)
            .px_4()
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
            .text_size(rems(1.))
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
