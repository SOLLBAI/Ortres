#![allow(dead_code)]

//! D8: search in files and the file picker, in the native app (#4217), following
//! `apps/web/src/components/search/ProjectContentSearchDialog.tsx`,
//! `HighlightedSearchLine.tsx`, `apps/web/src/components/files/ProjectFilePicker.tsx` and their
//! logic files. Colours, sizes and fonts come from `crate::theme::Theme` (F2); controls are private
//! until F3 lands; every server call and navigation goes through one `SearchAction` callback (F4).

pub mod strings;

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;

pub use strings as copy;

type OnAction = Arc<dyn Fn(SearchAction) + Send + Sync>;

pub const VISIBLE_MATCH_WINDOW: usize = 100;
pub const PROJECT_FILE_PICKER_RESULT_LIMIT: usize = 200;
pub const FILE_PICKER_VISIBLE_WINDOW: usize = 100;
pub const FILESYSTEM_READ_SCOPE: &str = "filesystem:read";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchMode {
    Command,
    Files,
    Content,
}

impl SearchMode {
    fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("files") => SearchMode::Files,
            Some("content") => SearchMode::Content,
            _ => SearchMode::Command,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SearchAction {
    SearchContent {
        environment_id: String,
        cwd: String,
        query: String,
        case_sensitive: bool,
        whole_word: bool,
        use_regex: bool,
    },
    SearchFiles {
        environment_id: String,
        cwd: String,
        query: String,
        limit: usize,
    },
    Close,
    Back,
    OpenFile {
        environment_id: String,
        path: String,
        line_number: Option<u32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKey {
    ArrowUp,
    ArrowDown,
    Enter,
    Escape,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteOpenIntent {
    Search { query: String },
    AddProject,
    NewThreadIn,
    ChangeTheme,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteReturnContext {
    pub query: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteUiState {
    pub open: bool,
    pub mode: SearchMode,
    pub open_intent: Option<PaletteOpenIntent>,
    pub session: u64,
    pub parent_search: Option<PaletteReturnContext>,
    pub restored_search: Option<PaletteReturnContext>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteUiAction {
    SetOpen {
        open: bool,
    },
    ToggleMode {
        mode: SearchMode,
    },
    OpenSearch {
        query: String,
    },
    OpenAddProject,
    OpenNewThreadIn,
    OpenChangeTheme,
    OpenChildSearch {
        mode: SearchMode,
        context: PaletteReturnContext,
    },
    BackToCommand,
}

pub fn reduce_palette_ui_state(state: PaletteUiState, action: PaletteUiAction) -> PaletteUiState {
    match action {
        PaletteUiAction::SetOpen { open } => PaletteUiState {
            open,
            mode: if open {
                SearchMode::Command
            } else {
                state.mode
            },
            open_intent: if open { state.open_intent } else { None },
            session: state.session,
            parent_search: None,
            restored_search: None,
        },
        PaletteUiAction::ToggleMode { mode } => {
            if state.open && state.mode == mode {
                PaletteUiState {
                    open: false,
                    mode,
                    open_intent: None,
                    session: state.session,
                    parent_search: None,
                    restored_search: None,
                }
            } else {
                PaletteUiState {
                    open: true,
                    mode,
                    open_intent: None,
                    session: state.session,
                    parent_search: None,
                    restored_search: None,
                }
            }
        }
        PaletteUiAction::OpenChildSearch { mode, context } => PaletteUiState {
            open: true,
            mode,
            open_intent: None,
            session: state.session,
            parent_search: Some(context),
            restored_search: None,
        },
        PaletteUiAction::BackToCommand => {
            if state.open && state.mode != SearchMode::Command {
                PaletteUiState {
                    open: true,
                    mode: SearchMode::Command,
                    open_intent: None,
                    session: state.session,
                    parent_search: None,
                    restored_search: state.parent_search.or(state.restored_search),
                }
            } else {
                state
            }
        }
        PaletteUiAction::OpenSearch { query } => PaletteUiState {
            open: true,
            mode: SearchMode::Command,
            open_intent: Some(PaletteOpenIntent::Search { query }),
            session: state.session + 1,
            parent_search: None,
            restored_search: None,
        },
        PaletteUiAction::OpenAddProject => PaletteUiState {
            open: true,
            mode: SearchMode::Command,
            open_intent: Some(PaletteOpenIntent::AddProject),
            session: state.session + 1,
            parent_search: None,
            restored_search: None,
        },
        PaletteUiAction::OpenNewThreadIn => PaletteUiState {
            open: true,
            mode: SearchMode::Command,
            open_intent: Some(PaletteOpenIntent::NewThreadIn),
            session: state.session + 1,
            parent_search: None,
            restored_search: None,
        },
        PaletteUiAction::OpenChangeTheme => PaletteUiState {
            open: true,
            mode: SearchMode::Command,
            open_intent: Some(PaletteOpenIntent::ChangeTheme),
            session: state.session + 1,
            parent_search: None,
            restored_search: None,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteSearchView {
    pub parent_query: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteSearchState {
    pub query: String,
    pub views: Vec<PaletteSearchView>,
}

pub fn create_palette_search_state(query: &str) -> PaletteSearchState {
    PaletteSearchState {
        query: query.to_owned(),
        views: Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteSearchAction {
    Query(String),
    Push { initial_query: Option<String> },
    Back,
    Reset { query: String },
}

pub fn reduce_palette_search_state(
    state: PaletteSearchState,
    action: PaletteSearchAction,
) -> PaletteSearchState {
    match action {
        PaletteSearchAction::Query(query) => PaletteSearchState {
            query,
            views: state.views,
        },
        PaletteSearchAction::Push { initial_query } => {
            let mut views = state.views;
            views.push(PaletteSearchView {
                parent_query: state.query,
            });
            PaletteSearchState {
                query: initial_query.unwrap_or_default(),
                views,
            }
        }
        PaletteSearchAction::Back => {
            let mut views = state.views;
            match views.pop() {
                Some(parent) => PaletteSearchState {
                    query: parent.parent_query,
                    views,
                },
                None => PaletteSearchState {
                    query: state.query,
                    views,
                },
            }
        }
        PaletteSearchAction::Reset { query } => create_palette_search_state(&query),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteGroupItem {
    pub value: String,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteGroup {
    pub value: String,
    pub label: String,
    pub items: Vec<PaletteGroupItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaletteRow {
    Label {
        key: String,
        label: String,
        first: bool,
    },
    Item {
        key: String,
        value: String,
        item_index: Option<usize>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteRows {
    pub rows: Vec<PaletteRow>,
    pub item_values: Vec<String>,
    pub row_index_by_item_index: Vec<usize>,
}

pub fn build_palette_rows(groups: &[PaletteGroup]) -> PaletteRows {
    let mut rows = Vec::new();
    let mut item_values = Vec::new();
    let mut row_index_by_item_index = Vec::new();
    for group in groups {
        if !group.label.is_empty() {
            rows.push(PaletteRow::Label {
                key: format!("group:{}", group.value),
                label: group.label.clone(),
                first: rows.is_empty(),
            });
        }
        for item in &group.items {
            let item_index = if item.disabled {
                None
            } else {
                let index = item_values.len();
                item_values.push(item.value.clone());
                row_index_by_item_index.push(rows.len());
                Some(index)
            };
            rows.push(PaletteRow::Item {
                key: format!("{}:{}", group.value, item.value),
                value: item.value.clone(),
                item_index,
            });
        }
    }
    PaletteRows {
        rows,
        item_values,
        row_index_by_item_index,
    }
}

pub fn find_highlighted_palette_item<'a>(
    groups: &'a [PaletteGroup],
    highlighted_item_value: Option<&str>,
) -> Option<&'a PaletteGroupItem> {
    let highlighted = highlighted_item_value?;
    for group in groups {
        for item in &group.items {
            if item.value == highlighted && !item.disabled {
                return Some(item);
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectEntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEntry {
    pub path: String,
    pub kind: ProjectEntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFilePickerMatch {
    pub name: String,
    pub name_match_indices: Vec<usize>,
    pub path: String,
    pub path_match_indices: Vec<usize>,
}

fn text_units(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

/// `normalizeSearchQuery(rawQuery, { trimLeadingPattern: /^[@./]+/ })` followed by removing all
/// whitespace, as in `ProjectFilePicker.logic.ts`.
pub fn normalize_file_query(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .trim_start_matches(|character| matches!(character, '@' | '.' | '/'))
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

fn file_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(separator) => &path[separator + 1..],
        None => path,
    }
}

fn find_match_indices(value: &str, query: &str) -> Option<Vec<usize>> {
    if query.is_empty() {
        return Some(Vec::new());
    }
    let normalized_units = text_units(&value.to_lowercase());
    let query_units = text_units(query);
    let source_spans: Option<Vec<(usize, usize)>> =
        if normalized_units.len() != text_units(value).len() {
            let mut spans = Vec::with_capacity(normalized_units.len());
            let mut source_offset = 0usize;
            for character in value.chars() {
                let start = source_offset;
                let end = start + character.len_utf16();
                let lowered_length = character
                    .to_lowercase()
                    .collect::<String>()
                    .encode_utf16()
                    .count();
                for _ in 0..lowered_length {
                    spans.push((start, end));
                }
                source_offset = end;
            }
            Some(spans)
        } else {
            None
        };
    let mut indices: Vec<usize> = Vec::new();
    let mut query_index = 0usize;
    for (value_index, unit) in normalized_units.iter().enumerate() {
        if *unit != query_units[query_index] {
            continue;
        }
        let (start, end) = source_spans
            .as_ref()
            .and_then(|spans| spans.get(value_index).copied())
            .unwrap_or((value_index, value_index + 1));
        let minimum = indices.last().map(|last| last + 1).unwrap_or(0);
        for index in start.max(minimum)..end {
            indices.push(index);
        }
        query_index += 1;
        if query_index == query_units.len() {
            return Some(indices);
        }
    }
    None
}

/// `getProjectFilePickerMatches` from `ProjectFilePicker.logic.ts`. Server-matched entries stay in
/// the list even when the client cannot find a highlight subsequence.
pub fn get_project_file_picker_matches(
    entries: &[ProjectEntry],
    raw_query: &str,
    limit: usize,
) -> Vec<ProjectFilePickerMatch> {
    if limit == 0 {
        return Vec::new();
    }
    let query = normalize_file_query(raw_query);
    let mut matches = Vec::new();
    for entry in entries {
        if entry.kind != ProjectEntryKind::File {
            continue;
        }
        let name = file_name(&entry.path);
        let name_match_indices = find_match_indices(name, &query).unwrap_or_default();
        let path_match_indices = find_match_indices(&entry.path, &query).unwrap_or_default();
        matches.push(ProjectFilePickerMatch {
            name: name.to_owned(),
            name_match_indices,
            path: entry.path.clone(),
            path_match_indices,
        });
        if matches.len() >= limit {
            break;
        }
    }
    matches
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentMatch {
    pub path: String,
    pub line_number: u32,
    pub line_content: String,
    pub match_ranges: Vec<MatchRange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeToken {
    pub content: String,
    pub offset: usize,
    pub color: Option<String>,
    pub font_style: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSegment {
    pub content: String,
    pub is_match: bool,
    pub start: usize,
    pub end: usize,
    pub token_index: usize,
}

/// `normalizeRanges` from `HighlightedSearchLine.tsx`: clamp, drop empty, sort, merge overlapping or
/// touching ranges.
pub fn normalize_match_ranges(line: &str, ranges: &[MatchRange]) -> Vec<MatchRange> {
    let line_length = text_units(line).len();
    let mut normalized: Vec<MatchRange> = ranges
        .iter()
        .map(|range| MatchRange {
            start: range.start.min(line_length),
            end: range.end.min(line_length),
        })
        .filter(|range| range.end > range.start)
        .collect();
    normalized.sort_by_key(|range| range.start);
    let mut merged: Vec<MatchRange> = Vec::new();
    for range in normalized {
        if let Some(previous) = merged.last_mut() {
            if range.start <= previous.end {
                previous.end = previous.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

fn utf16_slice(units: &[u16], start: usize, end: usize) -> String {
    let start = start.min(units.len());
    let end = end.min(units.len());
    String::from_utf16_lossy(&units[start..end])
}

fn split_token(
    line_units: &[u16],
    token: &CodeToken,
    token_index: usize,
    ranges: &[MatchRange],
) -> Vec<LineSegment> {
    let mut segments = Vec::new();
    let token_end = token.offset + text_units(&token.content).len();
    let mut cursor = token.offset;
    for range in ranges {
        if range.end <= cursor {
            continue;
        }
        if range.start >= token_end {
            break;
        }
        let match_start = cursor.max(range.start);
        if match_start > cursor {
            segments.push(LineSegment {
                content: utf16_slice(line_units, cursor, match_start),
                is_match: false,
                start: cursor,
                end: match_start,
                token_index,
            });
        }
        let match_end = token_end.min(range.end);
        segments.push(LineSegment {
            content: utf16_slice(line_units, match_start, match_end),
            is_match: true,
            start: match_start,
            end: match_end,
            token_index,
        });
        cursor = match_end;
    }
    if cursor < token_end {
        segments.push(LineSegment {
            content: utf16_slice(line_units, cursor, token_end),
            is_match: false,
            start: cursor,
            end: token_end,
            token_index,
        });
    }
    segments
}

/// `HighlightedTokens`: flat map `splitToken` across the line's tokens.
pub fn split_line_into_segments(
    line: &str,
    ranges: &[MatchRange],
    tokens: &[CodeToken],
) -> Vec<LineSegment> {
    let line_units = text_units(line);
    let mut segments = Vec::new();
    for (token_index, token) in tokens.iter().enumerate() {
        segments.extend(split_token(&line_units, token, token_index, ranges));
    }
    segments
}

/// Fallback highlight used while (or instead of) syntax highlighting: one plain token.
pub fn highlighted_line_segments(line: &str, ranges: &[MatchRange]) -> Vec<LineSegment> {
    let normalized = normalize_match_ranges(line, ranges);
    let tokens = [CodeToken {
        content: line.to_owned(),
        offset: 0,
        color: None,
        font_style: 0,
    }];
    split_line_into_segments(line, &normalized, &tokens)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentMatchGroup {
    pub path: String,
    pub matches: Vec<(usize, ContentMatch)>,
}

pub fn split_content_path(path: &str) -> (String, String) {
    match path.rfind('/') {
        Some(separator) => (
            path[separator + 1..].to_owned(),
            path[..separator].to_owned(),
        ),
        None => (path.to_owned(), String::new()),
    }
}

/// `groupMatches`: groups by first-seen path, keeping the absolute result index in `matches`.
pub fn group_content_matches(
    matches: &[ContentMatch],
    visible_count: usize,
) -> Vec<ContentMatchGroup> {
    let mut groups: Vec<ContentMatchGroup> = Vec::new();
    for (result_index, matched) in matches.iter().take(visible_count).enumerate() {
        match groups.iter_mut().find(|group| group.path == matched.path) {
            Some(group) => group.matches.push((result_index, matched.clone())),
            None => groups.push(ContentMatchGroup {
                path: matched.path.clone(),
                matches: vec![(result_index, matched.clone())],
            }),
        }
    }
    groups
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentStatus {
    Searching,
    Error(String),
    InvalidRegex,
    Truncated { results: usize, files: usize },
    Results { results: usize, files: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentSearchState {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub use_regex: bool,
    pub can_read_files: bool,
    pub is_checking_access: bool,
    pub has_query: bool,
    pub is_pending: bool,
    pub error: Option<String>,
    pub invalid_regex: bool,
    pub truncated: bool,
    pub matches: Vec<ContentMatch>,
    pub selected_index: usize,
    pub visible_count: usize,
}

impl Default for ContentSearchState {
    fn default() -> Self {
        Self {
            query: String::new(),
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
            can_read_files: false,
            is_checking_access: false,
            has_query: false,
            is_pending: false,
            error: None,
            invalid_regex: false,
            truncated: false,
            matches: Vec::new(),
            selected_index: 0,
            visible_count: VISIBLE_MATCH_WINDOW,
        }
    }
}

impl ContentSearchState {
    pub fn effective_visible_count(&self) -> usize {
        if self.selected_index >= self.visible_count {
            self.selected_index.saturating_add(VISIBLE_MATCH_WINDOW)
        } else {
            self.visible_count
        }
    }

    pub fn file_count(&self) -> usize {
        let mut paths = HashSet::new();
        for matched in &self.matches {
            paths.insert(matched.path.as_str());
        }
        paths.len()
    }

    pub fn can_open_matches(&self) -> bool {
        self.can_read_files && !self.is_pending && self.error.is_none()
    }

    pub fn show_search_status(&self) -> bool {
        self.can_read_files
            && (self.has_query || self.is_pending || self.error.is_some() || self.invalid_regex)
    }

    pub fn status(&self) -> Option<ContentStatus> {
        if !self.show_search_status() {
            return None;
        }
        if self.is_pending {
            return Some(ContentStatus::Searching);
        }
        if let Some(error) = self.error.as_ref().filter(|error| !error.is_empty()) {
            return Some(ContentStatus::Error(error.clone()));
        }
        if self.invalid_regex {
            return Some(ContentStatus::InvalidRegex);
        }
        let results = self.matches.len();
        let files = self.file_count();
        if self.truncated {
            Some(ContentStatus::Truncated { results, files })
        } else {
            Some(ContentStatus::Results { results, files })
        }
    }

    pub fn empty_message(&self) -> String {
        if self.is_checking_access {
            return copy::CHECKING_FILE_ACCESS.to_owned();
        }
        if !self.can_read_files {
            return self
                .error
                .clone()
                .filter(|error| !error.is_empty())
                .unwrap_or_else(|| copy::CANNOT_SEARCH_HOST_FILES.to_owned());
        }
        if self.has_query && !self.is_pending && self.error.is_none() {
            return copy::NO_RESULTS_FOUND.to_owned();
        }
        copy::TYPE_TO_SEARCH.to_owned()
    }

    pub fn reset_window(&mut self) {
        self.selected_index = 0;
        self.visible_count = VISIBLE_MATCH_WINDOW;
    }

    /// Starts a new search after the query changed: the old results are gone while the new query is
    /// pending, and selection returns to the first row.
    pub fn begin_query(&mut self, query: String) {
        self.query = query;
        self.has_query = !self.query.trim().is_empty();
        self.error = None;
        self.invalid_regex = false;
        self.truncated = false;
        self.matches.clear();
        self.is_pending = self.is_checking_access || (self.can_read_files && self.has_query);
        self.reset_window();
    }

    pub fn begin_options_change(&mut self) {
        if !self.has_query {
            return;
        }
        self.error = None;
        self.invalid_regex = false;
        self.truncated = false;
        self.matches.clear();
        self.is_pending = self.can_read_files;
        self.reset_window();
    }

    pub fn apply_result(
        &mut self,
        matches: Vec<ContentMatch>,
        truncated: bool,
        invalid_regex: bool,
        error: Option<String>,
        is_pending: bool,
    ) {
        self.matches = matches;
        self.truncated = truncated;
        self.invalid_regex = invalid_regex;
        self.error = error;
        self.is_pending = is_pending;
        self.has_query = !self.query.trim().is_empty();
        self.reset_window();
    }

    pub fn move_selection(&mut self, delta: i32) -> bool {
        let length = self.matches.len();
        if length == 0 {
            return false;
        }
        let current = self.selected_index as i64;
        let next = (current + i64::from(delta)).rem_euclid(length as i64) as usize;
        self.selected_index = next;
        if next >= self.visible_count {
            self.visible_count = next.saturating_add(VISIBLE_MATCH_WINDOW);
        }
        true
    }

    pub fn select_index(&mut self, index: usize) -> bool {
        if index >= self.matches.len() {
            return false;
        }
        self.selected_index = index;
        if index >= self.visible_count {
            self.visible_count = index.saturating_add(VISIBLE_MATCH_WINDOW);
        }
        true
    }

    pub fn load_more(&mut self) {
        self.visible_count = self
            .effective_visible_count()
            .saturating_add(VISIBLE_MATCH_WINDOW);
    }

    pub fn has_more(&self) -> bool {
        self.matches.len() > self.effective_visible_count()
    }

    pub fn grouped_matches(&self) -> Vec<ContentMatchGroup> {
        group_content_matches(&self.matches, self.effective_visible_count())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePickerState {
    pub query: String,
    pub matched_query: String,
    pub entries: Vec<ProjectEntry>,
    pub error: Option<String>,
    pub is_pending: bool,
    pub highlighted_item_value: Option<String>,
    pub visible_count: usize,
}

impl Default for FilePickerState {
    fn default() -> Self {
        Self {
            query: String::new(),
            matched_query: String::new(),
            entries: Vec::new(),
            error: None,
            is_pending: false,
            highlighted_item_value: None,
            visible_count: FILE_PICKER_VISIBLE_WINDOW,
        }
    }
}

impl FilePickerState {
    pub fn items(&self) -> Vec<ProjectFilePickerMatch> {
        if self.is_pending {
            return Vec::new();
        }
        get_project_file_picker_matches(
            &self.entries,
            &self.matched_query,
            PROJECT_FILE_PICKER_RESULT_LIMIT,
        )
    }

    pub fn has_matched_query(&self) -> bool {
        self.matched_query
            .chars()
            .any(|character| !character.is_whitespace())
    }

    pub fn highlighted_index(&self, items: &[ProjectFilePickerMatch]) -> Option<usize> {
        if items.is_empty() {
            return None;
        }
        if let Some(value) = self.highlighted_item_value.as_deref() {
            if let Some(path) = value.strip_prefix("file:") {
                if let Some(index) = items.iter().position(|item| item.path == path) {
                    return Some(index);
                }
            }
        }
        Some(0)
    }

    pub fn highlighted_path(&self) -> Option<String> {
        let items = self.items();
        self.highlighted_index(&items)
            .and_then(|index| items.get(index))
            .map(|item| item.path.clone())
    }

    pub fn effective_visible_count(&self, items: &[ProjectFilePickerMatch]) -> usize {
        let base = self.visible_count.max(1);
        match self.highlighted_index(items) {
            Some(index) if index >= base => index.saturating_add(FILE_PICKER_VISIBLE_WINDOW),
            _ => base,
        }
    }

    pub fn visible_items(&self) -> Vec<ProjectFilePickerMatch> {
        let items = self.items();
        let count = self.effective_visible_count(&items);
        items.into_iter().take(count).collect()
    }

    pub fn has_more(&self) -> bool {
        let items = self.items();
        items.len() > self.effective_visible_count(&items)
    }

    pub fn empty_state_message(&self) -> String {
        if let Some(error) = self.error.as_deref().filter(|error| !error.is_empty()) {
            return error.to_owned();
        }
        let is_searching = !self.query.trim().is_empty();
        if self.is_pending {
            return if is_searching {
                copy::SEARCHING_WORKSPACE_FILES.to_owned()
            } else {
                copy::INDEXING_WORKSPACE_FILES.to_owned()
            };
        }
        if is_searching {
            copy::NO_MATCHING_FILES.to_owned()
        } else {
            copy::NO_FILES_FOUND.to_owned()
        }
    }

    pub fn begin_query(&mut self, query: String) {
        self.query = query;
        self.error = None;
        self.is_pending = true;
        self.highlighted_item_value = None;
        self.visible_count = FILE_PICKER_VISIBLE_WINDOW;
    }

    pub fn apply_result(
        &mut self,
        entries: Vec<ProjectEntry>,
        matched_query: String,
        is_pending: bool,
        error: Option<String>,
    ) {
        self.entries = entries;
        self.matched_query = matched_query;
        self.is_pending = is_pending;
        self.error = error;
        self.visible_count = FILE_PICKER_VISIBLE_WINDOW;
    }

    pub fn selection_to(&mut self, delta: i32) -> bool {
        let items = self.items();
        if items.is_empty() {
            return false;
        }
        let current = self.highlighted_index(&items).unwrap_or(0);
        let length = items.len() as i64;
        let next = (current as i64 + i64::from(delta)).rem_euclid(length) as usize;
        self.highlighted_item_value = Some(format!("file:{}", items[next].path));
        if next >= self.visible_count {
            self.visible_count = next.saturating_add(FILE_PICKER_VISIBLE_WINDOW);
        }
        true
    }

    pub fn load_more(&mut self) {
        let items = self.items();
        self.visible_count = self
            .effective_visible_count(&items)
            .saturating_add(FILE_PICKER_VISIBLE_WINDOW);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveProjectTarget {
    pub environment_id: String,
    pub cwd: String,
    pub project_name: String,
    pub filesystem_read: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchModel {
    pub open: bool,
    pub mode: SearchMode,
    pub target: Option<ActiveProjectTarget>,
    pub content: ContentSearchState,
    pub files: FilePickerState,
}

fn parse_entry_kind(value: Option<&Value>) -> ProjectEntryKind {
    match value.and_then(Value::as_str) {
        Some("directory") => ProjectEntryKind::Directory,
        _ => ProjectEntryKind::File,
    }
}

impl SearchModel {
    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }

    pub fn from_fixture(value: &Value) -> Self {
        let object = value.as_object();
        let target = object
            .and_then(|object| object.get("target"))
            .and_then(Value::as_object)
            .map(|target| ActiveProjectTarget {
                environment_id: target
                    .get("environmentId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                cwd: target
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                project_name: target
                    .get("projectName")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                filesystem_read: target
                    .get("filesystemRead")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        let mode = object
            .and_then(|object| object.get("mode"))
            .and_then(Value::as_str)
            .map(|mode| SearchMode::from_name(Some(mode)))
            .unwrap_or(SearchMode::Content);
        let open = object
            .and_then(|object| object.get("open"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let content = object
            .and_then(|object| object.get("content"))
            .and_then(Value::as_object)
            .map(parse_content_state)
            .unwrap_or_default();
        let files = object
            .and_then(|object| object.get("files"))
            .and_then(Value::as_object)
            .map(parse_file_picker_state)
            .unwrap_or_default();
        Self {
            open,
            mode,
            target,
            content,
            files,
        }
    }

    pub fn content_aria_label(&self) -> String {
        match &self.target {
            Some(target) => {
                copy::SEARCH_FILE_CONTENTS_IN.replace("{project}", &target.project_name)
            }
            None => copy::SEARCH_PROJECT_CONTENTS.to_owned(),
        }
    }

    pub fn content_placeholder(&self) -> String {
        match &self.target {
            Some(target) => copy::SEARCH_IN.replace("{project}", &target.project_name),
            None => copy::SEARCH_PROJECT_CONTENTS_PLACEHOLDER.to_owned(),
        }
    }

    pub fn content_action(&self) -> Option<SearchAction> {
        if !self.content.can_read_files || !self.content.has_query {
            return None;
        }
        let target = self.target.as_ref()?;
        Some(SearchAction::SearchContent {
            environment_id: target.environment_id.clone(),
            cwd: target.cwd.clone(),
            query: self.content.query.clone(),
            case_sensitive: self.content.case_sensitive,
            whole_word: self.content.whole_word,
            use_regex: self.content.use_regex,
        })
    }

    fn emit_content_search(&self, on_action: &OnAction) {
        if let Some(action) = self.content_action() {
            on_action(action);
        }
    }

    pub fn content_set_query(&mut self, query: String, on_action: &OnAction) {
        self.content.begin_query(query);
        self.emit_content_search(on_action);
    }

    /// Toggles one of the search option buttons. Disabled buttons (no file access or no project)
    /// ignore the click, as in the web dialog.
    pub fn toggle_content_option(&mut self, option: ContentOption, on_action: &OnAction) -> bool {
        if self.target.is_none() || !self.content.can_read_files {
            return false;
        }
        match option {
            ContentOption::CaseSensitive => {
                self.content.case_sensitive = !self.content.case_sensitive
            }
            ContentOption::WholeWord => self.content.whole_word = !self.content.whole_word,
            ContentOption::UseRegex => self.content.use_regex = !self.content.use_regex,
        }
        self.content.begin_options_change();
        self.emit_content_search(on_action);
        true
    }

    pub fn content_select(&mut self, index: usize) -> bool {
        self.content.select_index(index)
    }

    pub fn content_load_more(&mut self) {
        self.content.load_more();
    }

    pub fn content_has_more(&self) -> bool {
        self.content.has_more()
    }

    pub fn content_groups(&self) -> Vec<ContentMatchGroup> {
        self.content.grouped_matches()
    }

    pub fn content_empty_message(&self) -> String {
        self.content.empty_message()
    }

    fn open_content_match(&mut self, matched: &ContentMatch, on_action: &OnAction) {
        let Some(target) = &self.target else {
            return;
        };
        if !self.content.can_open_matches() || !target.filesystem_read {
            return;
        }
        let environment_id = target.environment_id.clone();
        self.open = false;
        on_action(SearchAction::Close);
        on_action(SearchAction::OpenFile {
            environment_id,
            path: matched.path.clone(),
            line_number: Some(matched.line_number),
        });
    }

    pub fn content_open_selected(&mut self, on_action: &OnAction) -> bool {
        let Some(matched) = self
            .content
            .matches
            .get(self.content.selected_index)
            .cloned()
        else {
            return false;
        };
        let target_ok = self
            .target
            .as_ref()
            .is_some_and(|target| target.filesystem_read);
        if !self.content.can_open_matches() || !target_ok {
            return false;
        }
        self.open_content_match(&matched, on_action);
        true
    }

    fn handle_content_key(&mut self, key: SearchKey, on_action: &OnAction) -> bool {
        match key {
            SearchKey::ArrowDown => self.content.move_selection(1),
            SearchKey::ArrowUp => self.content.move_selection(-1),
            SearchKey::Enter => {
                if !self.content.can_open_matches() {
                    return true;
                }
                let Some(matched) = self
                    .content
                    .matches
                    .get(self.content.selected_index)
                    .cloned()
                else {
                    return false;
                };
                self.open_content_match(&matched, on_action);
                true
            }
            SearchKey::Escape => {
                self.go_back(on_action);
                true
            }
        }
    }

    pub fn files_aria_label(&self) -> &'static str {
        copy::FILE_PICKER
    }

    pub fn files_placeholder(&self) -> &'static str {
        copy::SEARCH_FILES_PLACEHOLDER
    }

    pub fn files_empty_message(&self) -> String {
        if self.target.is_none() {
            return copy::OPEN_PROJECT_TO_SEARCH.to_owned();
        }
        self.files.empty_state_message()
    }

    pub fn files_items(&self) -> Vec<ProjectFilePickerMatch> {
        self.files.items()
    }

    pub fn files_visible_items(&self) -> Vec<ProjectFilePickerMatch> {
        self.files.visible_items()
    }

    pub fn files_has_more(&self) -> bool {
        self.files.has_more()
    }

    pub fn files_highlighted_index(&self) -> Option<usize> {
        let items = self.files.items();
        self.files.highlighted_index(&items)
    }

    pub fn files_highlighted_path(&self) -> Option<String> {
        self.files.highlighted_path()
    }

    pub fn files_set_query(&mut self, query: String, on_action: &OnAction) {
        self.files.begin_query(query);
        self.emit_files_search(on_action);
    }

    fn emit_files_search(&self, on_action: &OnAction) {
        let Some(target) = &self.target else {
            return;
        };
        on_action(SearchAction::SearchFiles {
            environment_id: target.environment_id.clone(),
            cwd: target.cwd.clone(),
            query: self.files.query.clone(),
            limit: PROJECT_FILE_PICKER_RESULT_LIMIT,
        });
    }

    pub fn files_highlight(&mut self, path: &str) {
        self.files.highlighted_item_value = Some(format!("file:{path}"));
        let items = self.files.items();
        if let Some(index) = self.files.highlighted_index(&items) {
            if index >= self.files.visible_count {
                self.files.visible_count = index.saturating_add(FILE_PICKER_VISIBLE_WINDOW);
            }
        }
    }

    pub fn files_load_more(&mut self) {
        self.files.load_more();
    }

    pub fn files_execute_path(&mut self, path: &str, on_action: &OnAction) -> bool {
        let Some(target) = &self.target else {
            return false;
        };
        let items = self.files.items();
        if !items.iter().any(|item| item.path == path) {
            return false;
        }
        let environment_id = target.environment_id.clone();
        self.open = false;
        on_action(SearchAction::Close);
        on_action(SearchAction::OpenFile {
            environment_id,
            path: path.to_owned(),
            line_number: None,
        });
        true
    }

    pub fn files_execute_selected(&mut self, on_action: &OnAction) -> bool {
        let Some(path) = self.files.highlighted_path() else {
            return false;
        };
        self.files_execute_path(&path, on_action)
    }

    fn handle_files_key(&mut self, key: SearchKey, on_action: &OnAction) -> bool {
        match key {
            SearchKey::ArrowDown => self.files.selection_to(1),
            SearchKey::ArrowUp => self.files.selection_to(-1),
            SearchKey::Enter => self.files_execute_selected(on_action),
            SearchKey::Escape => {
                self.go_back(on_action);
                true
            }
        }
    }

    fn go_back(&mut self, on_action: &OnAction) {
        self.mode = SearchMode::Command;
        on_action(SearchAction::Back);
    }

    pub fn handle_key(
        &mut self,
        key: SearchKey,
        composing: bool,
        key_code_229: bool,
        on_action: &OnAction,
    ) -> bool {
        if (composing || key_code_229) && key != SearchKey::Escape {
            return false;
        }
        match self.mode {
            SearchMode::Content => self.handle_content_key(key, on_action),
            SearchMode::Files => self.handle_files_key(key, on_action),
            SearchMode::Command => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentOption {
    CaseSensitive,
    WholeWord,
    UseRegex,
}

fn parse_content_state(content: &serde_json::Map<String, Value>) -> ContentSearchState {
    let matches = content
        .get("matches")
        .and_then(Value::as_array)
        .map(|matches| {
            matches
                .iter()
                .filter_map(|matched| {
                    let object = matched.as_object()?;
                    let ranges = object
                        .get("matchRanges")
                        .and_then(Value::as_array)
                        .map(|ranges| {
                            ranges
                                .iter()
                                .filter_map(|range| {
                                    Some(MatchRange {
                                        start: range.get("start")?.as_u64()? as usize,
                                        end: range.get("end")?.as_u64()? as usize,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(ContentMatch {
                        path: object.get("path")?.as_str()?.to_owned(),
                        line_number: object.get("lineNumber")?.as_u64()? as u32,
                        line_content: object
                            .get("lineContent")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        match_ranges: ranges,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    ContentSearchState {
        query: content
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        case_sensitive: content
            .get("caseSensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        whole_word: content
            .get("wholeWord")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        use_regex: content
            .get("useRegex")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        can_read_files: content
            .get("canReadFiles")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_checking_access: content
            .get("isCheckingAccess")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        has_query: content
            .get("hasQuery")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_pending: content
            .get("isPending")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        error: content
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned),
        invalid_regex: content
            .get("invalidRegex")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        truncated: content
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        matches,
        selected_index: 0,
        visible_count: VISIBLE_MATCH_WINDOW,
    }
}

fn parse_file_picker_state(files: &serde_json::Map<String, Value>) -> FilePickerState {
    let entries = files
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some(ProjectEntry {
                        path: entry.get("path")?.as_str()?.to_owned(),
                        kind: parse_entry_kind(entry.get("kind")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    FilePickerState {
        query: files
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        matched_query: files
            .get("matchedQuery")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        entries,
        error: files
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned),
        is_pending: files
            .get("isPending")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        highlighted_item_value: None,
        visible_count: FILE_PICKER_VISIBLE_WINDOW,
    }
}

pub fn format_count(value: usize) -> String {
    let digits = value.to_string();
    let mut formatted = String::new();
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted
}

pub fn fuzzy_text_parts(value: &str, indices: &[usize], active: bool) -> Vec<(String, bool)> {
    if !active {
        return vec![(value.to_owned(), false)];
    }
    let units = text_units(value);
    let mut parts: Vec<(String, bool)> = Vec::new();
    let mut start = 0usize;
    for &index in indices {
        if index >= units.len() {
            continue;
        }
        if start < index {
            parts.push((utf16_slice(&units, start, index), false));
        }
        parts.push((utf16_slice(&units, index, index + 1), true));
        start = index + 1;
    }
    if start < units.len() {
        parts.push((utf16_slice(&units, start, units.len()), false));
    }
    parts
}

pub struct SearchScreen {
    theme: Theme,
    model: SearchModel,
    on_action: OnAction,
    focus: FocusHandle,
}

impl SearchScreen {
    pub fn new(theme: Theme, model: SearchModel, on_action: OnAction, focus: FocusHandle) -> Self {
        Self {
            theme,
            model,
            on_action,
            focus,
        }
    }

    pub fn model(&self) -> &SearchModel {
        &self.model
    }

    fn search_field(
        &self,
        theme: &Theme,
        value: &str,
        placeholder: &str,
        disabled: bool,
        accessory: Option<AnyElement>,
    ) -> AnyElement {
        let text_color = if value.is_empty() {
            if disabled {
                theme.colors.muted_foreground
            } else {
                theme.colors.placeholder
            }
        } else {
            theme.colors.popover_foreground
        };
        let text = if value.is_empty() { placeholder } else { value };
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .flex_1()
                    .text_size(theme.typography.interface_size)
                    .text_color(text_color)
                    .child(text.to_owned()),
            );
        if let Some(accessory) = accessory {
            row = row.child(accessory);
        }
        row.into_any_element()
    }

    fn option_button(
        &self,
        id: &str,
        glyph: &str,
        _label: &str,
        active: bool,
        disabled: bool,
        option: ContentOption,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let background = if active {
            theme.colors.secondary
        } else {
            theme.colors.transparent
        };
        let text_color = if disabled {
            theme.colors.muted_foreground
        } else if active {
            theme.colors.secondary_foreground
        } else {
            theme.colors.muted_foreground
        };
        let button = div()
            .id(SharedString::from(id.to_owned()))
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .bg(background)
            .text_color(text_color)
            .text_size(theme.typography.text_2xs)
            .child(glyph.to_owned());
        if disabled {
            button.into_any_element()
        } else {
            button
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        if this.model.toggle_content_option(option, &this.on_action) {
                            cx.notify();
                        }
                    }),
                )
                .into_any_element()
        }
    }

    fn content_footer(&self, theme: &Theme) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_color(theme.colors.border)
            .text_size(theme.typography.text_2xs)
            .text_color(theme.colors.muted_foreground)
            .child(format!("↑↓ {}", copy::NAVIGATE))
            .child(format!("{} {}", copy::ENTER, copy::OPEN_FILE))
            .child(format!("{} {}", copy::ESC, copy::BACK))
            .into_any_element()
    }

    fn palette_frame(
        &self,
        theme: &Theme,
        header: AnyElement,
        body: AnyElement,
        footer: AnyElement,
    ) -> AnyElement {
        div()
            .id("search-dialog")
            .w(px(680.0))
            .flex()
            .flex_col()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .child(header)
            .child(body)
            .child(footer)
            .into_any_element()
    }

    fn centered_message(&self, theme: &Theme, message: &str) -> AnyElement {
        div()
            .flex()
            .justify_center()
            .items_center()
            .px_6()
            .py_10()
            .text_size(theme.typography.interface_size)
            .text_color(theme.colors.muted_foreground)
            .child(message.to_owned())
            .into_any_element()
    }

    fn render_content_status(&self, theme: &Theme) -> Option<AnyElement> {
        let status = self.model.content.status()?;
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
        let text_color = if destructive {
            theme.colors.destructive
        } else {
            theme.colors.muted_foreground
        };
        Some(
            div()
                .flex()
                .items_center()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(theme.colors.border)
                .text_size(theme.typography.text_2xs)
                .text_color(text_color)
                .child(text)
                .into_any_element(),
        )
    }

    fn render_line_segments(&self, theme: &Theme, segments: &[LineSegment]) -> AnyElement {
        div()
            .flex()
            .items_center()
            .children(segments.iter().map(|segment| {
                let element = div()
                    .text_size(theme.typography.code_size)
                    .child(segment.content.clone());
                if segment.is_match {
                    element
                        .bg(theme.colors.secondary)
                        .text_color(theme.colors.secondary_foreground)
                        .into_any_element()
                } else {
                    element.into_any_element()
                }
            }))
            .into_any_element()
    }

    fn render_content_row(
        &self,
        theme: &Theme,
        result_index: usize,
        matched: &ContentMatch,
        selected: bool,
        openable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let segments = highlighted_line_segments(&matched.line_content, &matched.match_ranges);
        let row = div()
            .id(SharedString::from(format!("content-row-{result_index}")))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_1()
            .cursor_pointer()
            .child(
                div()
                    .w(px(40.0))
                    .flex()
                    .justify_end()
                    .text_size(theme.typography.code_size)
                    .text_color(theme.colors.muted_foreground)
                    .child(matched.line_number.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(self.render_line_segments(theme, &segments)),
            );
        let row = if selected {
            row.bg(theme.colors.accent)
                .text_color(theme.colors.accent_foreground)
        } else if openable {
            row.text_color(theme.colors.popover_foreground)
        } else {
            row.text_color(theme.colors.muted_foreground)
        };
        row.on_click(
            cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                if !this.model.content.can_open_matches() {
                    return;
                }
                this.model.content_select(result_index);
                this.model.content_open_selected(&this.on_action);
                cx.notify();
            }),
        )
        .into_any_element()
    }

    fn render_content_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.model.target.is_none() {
            return self.centered_message(theme, copy::OPEN_PROJECT_TO_SEARCH);
        }
        if self.model.content.matches.is_empty() {
            return self.centered_message(theme, &self.model.content_empty_message());
        }
        let openable = self.model.content.can_open_matches();
        let groups = self.model.content_groups();
        let mut rows: Vec<AnyElement> = Vec::new();
        for group in &groups {
            let (name, directory) = split_content_path(&group.path);
            let mut header = div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .bg(theme.colors.popover)
                .text_size(theme.typography.text_2xs)
                .child(
                    div()
                        .text_color(theme.colors.popover_foreground)
                        .child(name),
                );
            if !directory.is_empty() {
                header = header.child(
                    div()
                        .flex_1()
                        .overflow_hidden()
                        .text_color(theme.colors.muted_foreground)
                        .child(directory),
                );
            } else {
                header = header.child(div().flex_1());
            }
            header = header.child(
                div()
                    .px_1()
                    .rounded(theme.sizes.radius_sm)
                    .bg(theme.colors.muted)
                    .text_color(theme.colors.muted_foreground)
                    .child(group.matches.len().to_string()),
            );
            rows.push(header.into_any_element());
            for (result_index, matched) in &group.matches {
                rows.push(self.render_content_row(
                    theme,
                    *result_index,
                    matched,
                    *result_index == self.model.content.selected_index,
                    openable,
                    cx,
                ));
            }
        }
        if self.model.content_has_more() {
            rows.push(
                div()
                    .id("content-load-more")
                    .h(px(32.0))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                        this.model.content_load_more();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .py_2()
            .children(rows)
            .into_any_element()
    }

    fn render_content_dialog(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let target_present = self.model.target.is_some();
        let disabled = !target_present || !self.model.content.can_read_files;
        let accessory = if target_present {
            let options_disabled = !self.model.content.can_read_files;
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.muted)
                    .child(self.option_button(
                        "content-option-case",
                        "Aa",
                        copy::MATCH_CASE,
                        self.model.content.case_sensitive,
                        options_disabled,
                        ContentOption::CaseSensitive,
                        theme,
                        cx,
                    ))
                    .child(self.option_button(
                        "content-option-word",
                        "ab",
                        copy::MATCH_WHOLE_WORD,
                        self.model.content.whole_word,
                        options_disabled,
                        ContentOption::WholeWord,
                        theme,
                        cx,
                    ))
                    .child(self.option_button(
                        "content-option-regex",
                        ".*",
                        copy::USE_REGULAR_EXPRESSION,
                        self.model.content.use_regex,
                        options_disabled,
                        ContentOption::UseRegex,
                        theme,
                        cx,
                    ))
                    .into_any_element(),
            )
        } else {
            None
        };
        let placeholder = self.model.content_placeholder();
        let header = div()
            .flex()
            .flex_col()
            .child(self.search_field(
                theme,
                &self.model.content.query,
                &placeholder,
                disabled,
                accessory,
            ))
            .into_any_element();
        let mut body = div().flex().flex_col();
        if let Some(status) = self.render_content_status(theme) {
            body = body.child(status);
        }
        body = body.child(self.render_content_body(theme, cx));
        self.palette_frame(
            theme,
            header,
            body.into_any_element(),
            self.content_footer(theme),
        )
    }

    fn fuzzy_text(
        &self,
        theme: &Theme,
        value: &str,
        indices: &[usize],
        active: bool,
        foreground: Hsla,
        muted: Hsla,
    ) -> AnyElement {
        let parts = fuzzy_text_parts(value, indices, active);
        div()
            .flex()
            .items_center()
            .text_size(theme.typography.interface_size)
            .children(parts.into_iter().map(|(text, matched)| {
                if matched {
                    div().text_color(foreground).child(text).into_any_element()
                } else {
                    div().text_color(muted).child(text).into_any_element()
                }
            }))
            .into_any_element()
    }

    fn render_file_row(
        &self,
        theme: &Theme,
        index: usize,
        item: &ProjectFilePickerMatch,
        active: bool,
        has_matched_query: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = div()
            .id(SharedString::from(format!("file-row-{index}")))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .cursor_pointer()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .overflow_hidden()
                    .child(self.fuzzy_text(
                        theme,
                        &item.name,
                        &item.name_match_indices,
                        has_matched_query,
                        if active {
                            theme.colors.accent_foreground
                        } else {
                            theme.colors.popover_foreground
                        },
                        if active {
                            theme.colors.accent_foreground
                        } else {
                            theme.colors.muted_foreground
                        },
                    ))
                    .child(self.fuzzy_text(
                        theme,
                        &item.path,
                        &item.path_match_indices,
                        has_matched_query,
                        if active {
                            theme.colors.accent_foreground
                        } else {
                            theme.colors.foreground
                        },
                        if active {
                            theme.colors.accent_foreground
                        } else {
                            theme.colors.muted_foreground
                        },
                    )),
            );
        let row = if active {
            row.bg(theme.colors.accent)
        } else {
            row
        };
        let path = item.path.clone();
        row.on_click(
            cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                this.model.files_highlight(&path);
                this.model.files_execute_selected(&this.on_action);
                cx.notify();
            }),
        )
        .into_any_element()
    }

    fn render_files_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(target) = &self.model.target else {
            return self.centered_message(theme, copy::OPEN_PROJECT_TO_SEARCH);
        };
        let project_name = target.project_name.clone();
        let items = self.model.files_items();
        if items.is_empty() {
            return self.centered_message(theme, &self.model.files_empty_message());
        }
        let visible_count = self.model.files.effective_visible_count(&items);
        let highlighted_index = self.model.files_highlighted_index();
        let has_matched_query = self.model.files.has_matched_query();
        let mut rows: Vec<AnyElement> = Vec::new();
        rows.push(
            div()
                .px_2()
                .py_1()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(project_name)
                .into_any_element(),
        );
        for (index, item) in items.iter().take(visible_count).enumerate() {
            rows.push(self.render_file_row(
                theme,
                index,
                item,
                highlighted_index == Some(index),
                has_matched_query,
                cx,
            ));
        }
        if self.model.files_has_more() {
            rows.push(
                div()
                    .id("files-load-more")
                    .h(px(32.0))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                        this.model.files_load_more();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_col()
            .p_2()
            .children(rows)
            .into_any_element()
    }

    fn render_palette(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        match self.model.mode {
            SearchMode::Content => self.render_content_dialog(theme, cx),
            SearchMode::Files => {
                let files_header = self.search_field(
                    theme,
                    &self.model.files.query,
                    self.model.files_placeholder(),
                    self.model.target.is_none(),
                    None,
                );
                let body = self.render_files_body(theme, cx);
                self.palette_frame(theme, files_header, body, self.content_footer(theme))
            }
            SearchMode::Command => div().into_any_element(),
        }
    }
}

impl Render for SearchScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let body_size = theme.typography.interface_size;
        let dialog = if self.model.open {
            self.render_palette(&theme, cx)
        } else {
            div().into_any_element()
        };
        div()
            .id("search-screen")
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(72.0))
            .px_6()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(body_size)
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|this, event: &KeyDownEvent, _: &mut Window, cx| {
                    let key = match event.keystroke.key.as_str() {
                        "up" => Some(SearchKey::ArrowUp),
                        "down" => Some(SearchKey::ArrowDown),
                        "enter" => Some(SearchKey::Enter),
                        "escape" => Some(SearchKey::Escape),
                        _ => None,
                    };
                    let Some(key) = key else {
                        return;
                    };
                    if key == SearchKey::Escape && event.is_held {
                        return;
                    }
                    if this.model.handle_key(key, false, false, &this.on_action) {
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .child(dialog)
    }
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
            size: size(px(900.0), px(760.0)),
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

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "D8";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
