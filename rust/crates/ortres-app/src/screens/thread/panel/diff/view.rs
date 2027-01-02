//! Draws a diff: a [`Document`] in, a view out. The diff tab and the review of a pull request
//! both use it. It knows nothing about the server.
//!
//! Keys: the arrows, Page Up/Down, Home and End move through the rows, with Shift they mark
//! lines; Enter folds a file or comments on the marked lines.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::pull_request_diff_fold::{
    DiffFoldOverride, FileDiffFoldChoices, is_file_diff_collapsed,
};
use ortres_shared::changed_file_kind::is_test_changed_file;

use super::comment::{Comment, on_diff};
use super::expand::{Wanted, reproduces};
use super::patch::{Change, Document, File, Line, LineKind};
use super::rows::{Row, rows};
use super::strings;
use crate::screens::thread::panel::shared::{code_column, code_font};
use crate::screens::thread::panel::tree::step;
use crate::theme::{Appearance, Theme};
use crate::ui::Control as _;
use crate::ui::input::textarea_state;
use crate::ui::markdown::syntax::Syntax;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton, TextareaField};

const LINE_HEIGHT: f32 = 20.;
const FILE_HEIGHT: f32 = 32.;
/// Longer lines are cut on screen: laying one out would hold up the window.
const LONGEST_LINE: usize = 4_000;
/// The height of the strip that says how many lines were left out.
const SEPARATOR_HEIGHT: f32 = 24.;
/// The bar before a changed line.
const BAR_WIDTH: f32 = 4.;
const HORIZONTAL_STEP: f32 = 40.;

pub type OnComment = Rc<dyn Fn(Comment, &mut Window, &mut App)>;
/// A second way to send a comment, on a button of its own.
#[derive(Clone)]
pub struct Post {
    pub label: &'static str,
    pub send: OnComment,
    /// Why a comment cannot go this way, if so.
    pub refuses: Rc<dyn Fn(&Comment, &App) -> Option<SharedString>>,
    /// It is the main button, and what Ctrl+Enter does.
    pub first: bool,
}

/// What a page adds at the end of the row that names a file.
pub type FileExtra = Rc<dyn Fn(&File, &mut App) -> AnyElement>;
pub type OnOpenFile = Rc<dyn Fn(&str, &mut Window, &mut App)>;
/// Asks for the contents of a file; the answer goes to [`DiffView::give_contents`].
pub type OnExpand = Rc<dyn Fn(Wanted, &mut Window, &mut App)>;
/// Asks for the patch of one listed file, by its key and path; the answer goes to
/// [`DiffView::give_patch`].
pub type OnPatch = Rc<dyn Fn(String, String, &mut Window, &mut App)>;
/// As many patches are read at once as the web app reads.
const MOST_PATCHES: usize = 4;

/// How far the patch of a listed file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fetch {
    Needed,
    Asked,
    Failed,
    Read { cut: bool },
}

/// Draws the note with this key.
pub type NoteView = Rc<dyn Fn(&str, &mut App) -> AnyElement>;

/// Something that stands under one line of the diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub path: String,
    /// Whether `number` counts the old file.
    pub before: bool,
    pub number: u32,
    pub key: String,
}

/// The file and line that `note` stands under, when the diff has them.
pub fn note_place(document: &Document, note: &Note) -> Option<(usize, usize)> {
    let file = document.files.iter().position(|it| it.path == note.path)?;
    let line = document.files[file].lines.iter().position(|line| {
        if note.before {
            line.old == note.number && line.kind != LineKind::Added
        } else {
            line.new == note.number && line.kind != LineKind::Removed
        }
    })?;
    Some((file, line))
}

/// Where a diff was scrolled to, by the file at the top and the rows into it.
#[derive(Clone, Debug)]
pub struct ScrollPlace {
    pub file: String,
    pub rows_in: usize,
    pub offset: Pixels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiffOptions {
    /// Two columns instead of one.
    pub split: bool,
    pub wrap: bool,
    pub hide_tests: bool,
    /// Files start folded.
    pub collapsed: bool,
}

/// A line a comment is on, as another version of the diff can be searched for it.
struct Spot {
    /// `number` counts the old file.
    before: bool,
    number: u32,
    text: String,
}

/// The path of a comment's file, and its first and last line.
type Anchor = (String, Spot, Spot);

struct Draft {
    file: usize,
    first: usize,
    last: usize,
    /// Set while the diff has no line to show the comment under; the indices mean nothing then.
    lost: Option<Anchor>,
    input: Entity<TextareaState>,
    _submit: Subscription,
}

/// Code selected by dragging across diff rows, in row order. Rows scrolled away stay selected.
#[derive(Clone, Copy)]
struct CodeSelection {
    anchor_row: usize,
    anchor_before: bool,
    focus_row: usize,
    focus_before: bool,
    dragging: bool,
}

pub struct DiffView {
    document: Arc<Document>,
    options: DiffOptions,
    folds: FileDiffFoldChoices,
    rows: Vec<Row>,
    list: ListState,
    /// How far the code is scrolled sideways while lines do not wrap.
    offset: f32,
    focus: FocusHandle,
    /// The row that the keys are on, and where the marked lines began.
    at: Option<usize>,
    mark: Option<usize>,
    selection: Option<CodeSelection>,
    draft: Option<Draft>,
    on_comment: Option<OnComment>,
    post: Option<Post>,
    on_open_file: Option<OnOpenFile>,
    on_expand: Option<OnExpand>,
    on_patch: Option<OnPatch>,
    /// The listed files by [`File::key`]; a file that is not here came with its lines.
    patches: HashMap<String, Fetch>,
    /// The files before and after their change, by [`File::key`], as far as they were asked for.
    contents: HashMap<String, (String, String)>,
    /// What waits for contents: the file, and the hunk to show the lines before.
    waiting: Option<(String, Option<usize>)>,
    notes: Vec<Note>,
    note_view: Option<NoteView>,
    file_extra: Option<FileExtra>,
    /// What the button that sends a comment says.
    comment_label: &'static str,
}

impl DiffView {
    pub fn new(options: DiffOptions, cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        let view = cx.weak_entity();
        // The name of the file at the top changes while the list scrolls by itself.
        list.set_scroll_handler(move |_, _, cx| {
            let _ = view.update(cx, |_, cx| cx.notify());
        });
        Self {
            document: Arc::default(),
            options,
            folds: FileDiffFoldChoices::new(),
            rows: Vec::new(),
            list,
            offset: 0.,
            focus: cx.focus_handle(),
            at: None,
            mark: None,
            selection: None,
            draft: None,
            on_comment: None,
            post: None,
            on_open_file: None,
            on_expand: None,
            on_patch: None,
            patches: HashMap::new(),
            contents: HashMap::new(),
            waiting: None,
            notes: Vec::new(),
            note_view: None,
            file_extra: None,
            comment_label: strings::COMMENT,
        }
    }

    /// Lets the reader comment on lines. Without it the lines cannot be marked.
    pub fn on_comment(mut self, handler: OnComment) -> Self {
        self.on_comment = Some(handler);
        self
    }

    /// Offers the second button, or takes it away.
    pub fn set_post(&mut self, post: Option<Post>, cx: &mut Context<Self>) {
        self.post = post;
        cx.notify();
    }

    pub fn offers_post(&self) -> bool {
        self.post.is_some()
    }

    /// Makes the name of a file open that file.
    pub fn on_open_file(mut self, handler: OnOpenFile) -> Self {
        self.on_open_file = Some(handler);
        self
    }

    pub fn comment_label(mut self, label: &'static str) -> Self {
        self.comment_label = label;
        self
    }

    pub fn file_extra(mut self, extra: FileExtra) -> Self {
        self.file_extra = Some(extra);
        self
    }

    pub fn on_expand(mut self, handler: OnExpand) -> Self {
        self.on_expand = Some(handler);
        self
    }

    pub fn on_patch(mut self, handler: OnPatch) -> Self {
        self.on_patch = Some(handler);
        self
    }

    /// Shows a list of files whose patches are read as they come into view. `same` says that
    /// it is a newer list of the diff on screen, whose lines stay until they are read again.
    pub fn set_listed(&mut self, mut document: Document, same: bool, cx: &mut Context<Self>) {
        if same {
            document.carry(&self.document, |key| self.patches.contains_key(key));
        }
        let patches = document
            .files
            .iter()
            .map(|file| (file.key.clone(), Fetch::Needed))
            .collect();
        let document = Arc::new(document);
        if same {
            self.refresh_document(document, cx);
        } else {
            self.set_document(document, cx);
        }
        self.patches = patches;
        cx.notify();
    }

    /// Takes the patch of a listed file, or without one notes that it did not come.
    pub fn give_patch(
        &mut self,
        key: &str,
        patch: Option<(Document, bool)>,
        cx: &mut Context<Self>,
    ) {
        if self.patches.get(key) != Some(&Fetch::Asked) {
            return;
        }
        let file = self.document.files.iter().position(|file| file.key == key);
        let Some(file) = file else {
            return;
        };
        let anchor = self.anchor();
        let fetched = match patch {
            // A change of whitespace alone leaves no patch while whitespace is hidden.
            Some((patch, cut)) if patch.files.is_empty() => Fetch::Read { cut },
            Some((patch, cut)) if Arc::make_mut(&mut self.document).fill(file, &patch) => {
                self.contents.remove(key);
                self.waiting.take_if(|(wanted, _)| wanted == key);
                Fetch::Read { cut }
            }
            _ => Fetch::Failed,
        };
        self.patches.insert(key.to_owned(), fetched);
        self.place_draft(anchor);
        self.lay_out(cx);
    }

    fn retry_patch(&mut self, key: &str, cx: &mut Context<Self>) {
        self.patches.insert(key.to_owned(), Fetch::Needed);
        cx.notify();
    }

    /// Asks for the patch of a file that is on screen and unfolded.
    fn want_patch(&mut self, file: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(handler), Some(held)) = (self.on_patch.clone(), self.document.files.get(file))
        else {
            return;
        };
        if self.patches.get(&held.key) != Some(&Fetch::Needed) || self.is_collapsed(held) {
            return;
        }
        let asked = self.patches.values().filter(|it| **it == Fetch::Asked);
        if asked.count() >= MOST_PATCHES {
            return;
        }
        let (key, path) = (held.key.clone(), held.path.clone());
        self.patches.insert(key.clone(), Fetch::Asked);
        // The page answers into this view, which is busy while it draws.
        window.defer(cx, move |window, cx| handler(key, path, window, cx));
    }

    /// Takes the contents asked for and shows what waited for them. `false` when they are not
    /// the ones the diff was made from.
    pub fn give_contents(
        &mut self,
        key: &str,
        old: String,
        new: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((wanted, hunk)) = self.waiting.take_if(|(wanted, _)| wanted == key) else {
            return true;
        };
        let file = self.document.files.iter().find(|file| file.key == wanted);
        let Some(file) = file else {
            return true;
        };
        if !reproduces(&self.document, file, &old, &new) {
            return false;
        }
        self.contents.insert(wanted.clone(), (old, new));
        self.show_lines(&wanted, hunk, cx);
        true
    }

    /// The contents did not come.
    pub fn contents_failed(&mut self, key: &str) {
        self.waiting.take_if(|(wanted, _)| wanted == key);
    }

    fn can_expand(&self) -> bool {
        self.on_expand.is_some() && !self.document.raw
    }

    /// Shows the lines left out before the hunk at `hunk`, or after the last one, asking for
    /// the file first where it is not held.
    fn expand(
        &mut self,
        file: usize,
        hunk: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(handler), Some(held)) = (self.on_expand.clone(), self.document.files.get(file))
        else {
            return;
        };
        let wanted = Wanted::of(held);
        if self.contents.contains_key(&wanted.key) {
            self.show_lines(&wanted.key, hunk, cx);
            return;
        }
        if self.waiting.is_some() {
            return;
        }
        self.waiting = Some((wanted.key.clone(), hunk));
        // The page answers into this view, which is busy until the click is over.
        window.defer(cx, move |window, cx| handler(wanted, window, cx));
    }

    fn show_lines(&mut self, key: &str, hunk: Option<usize>, cx: &mut Context<Self>) {
        let files = &self.document.files;
        let file = files.iter().position(|file| file.key == key);
        let (Some(file), Some((_, contents))) = (file, self.contents.get(key)) else {
            return;
        };
        let before = files[file].lines.len();
        let document = Arc::make_mut(&mut self.document);
        document.expand(file, hunk, contents);
        let added = document.files[file].lines.len() - before;
        // A comment being written stays on its lines.
        if let (Some(draft), Some(hunk)) = (&mut self.draft, hunk)
            && draft.lost.is_none()
            && draft.file == file
            && draft.first > hunk
        {
            draft.first += added;
            draft.last += added;
        }
        self.at = None;
        self.mark = None;
        self.lay_out(cx);
    }

    pub fn note_view(mut self, view: NoteView) -> Self {
        self.note_view = Some(view);
        self
    }

    pub fn set_notes(&mut self, notes: Vec<Note>, cx: &mut Context<Self>) {
        if notes != self.notes {
            self.notes = notes;
            self.lay_out(cx);
        }
    }

    /// Whether the reader is close enough to the end to need the next part of the diff.
    pub fn is_near_end(&self) -> bool {
        const AHEAD: usize = 200;
        self.list.logical_scroll_top().item_ix + AHEAD >= self.rows.len()
    }

    /// Folds or unfolds files by their keys.
    pub fn fold(&mut self, files: Vec<(String, bool)>, cx: &mut Context<Self>) {
        if !files.is_empty() {
            self.folds.extend(files);
            self.lay_out(cx);
        }
    }

    pub fn document(&self) -> &Arc<Document> {
        &self.document
    }

    /// Shows another diff. Files folded by hand stay so while they are in it.
    pub fn set_document(&mut self, document: Arc<Document>, cx: &mut Context<Self>) {
        self.patches.clear();
        self.document = document;
        self.contents.clear();
        self.waiting = None;
        self.draft = None;
        self.at = None;
        self.mark = None;
        self.selection = None;
        self.offset = 0.;
        self.lay_out(cx);
        self.list.scroll_to(ListOffset::default());
    }

    /// Shows a newer version of the same diff and keeps the file at the top where it was.
    pub fn refresh_document(&mut self, document: Arc<Document>, cx: &mut Context<Self>) {
        if document == self.document {
            return;
        }
        let top = self.list.logical_scroll_top();
        let file = self.rows.get(top.item_ix).and_then(|row| row.file());
        let from = file.and_then(|file| {
            let start = self.rows.iter().position(|row| *row == Row::File(file))?;
            Some((
                self.document.files.get(file)?.key.clone(),
                top.item_ix - start,
            ))
        });
        // A comment being written goes along to the new version.
        let (anchor, draft) = (self.anchor(), self.draft.take());
        self.set_document(document, cx);
        if draft.is_some() {
            self.draft = draft;
            self.place_draft(anchor);
            self.lay_out(cx);
        }
        let Some((key, rows_in)) = from else {
            return;
        };
        let place = self.document.files.iter().position(|file| file.key == key);
        let start = place.and_then(|file| self.rows.iter().position(|row| *row == Row::File(file)));
        if let Some(start) = start {
            let rows = self.rows[start + 1..]
                .iter()
                .take_while(|row| !matches!(row, Row::File(_)))
                .count();
            self.list.scroll_to(ListOffset {
                item_ix: start + rows_in.min(rows),
                offset_in_item: top.offset_in_item,
            });
        }
    }

    /// The file at the top and the rows into it, so another diff can put the same place back.
    pub fn scroll_place(&self) -> Option<ScrollPlace> {
        let top = self.list.logical_scroll_top();
        let file = self.rows.get(top.item_ix).and_then(|row| row.file())?;
        let start = self.rows.iter().position(|row| *row == Row::File(file))?;
        let key = self.document.files.get(file)?.key.clone();
        Some(ScrollPlace {
            file: key,
            rows_in: top.item_ix - start,
            offset: top.offset_in_item,
        })
    }

    pub fn restore_scroll(&mut self, place: &ScrollPlace, cx: &mut Context<Self>) {
        let Some(file) = self
            .document
            .files
            .iter()
            .position(|file| file.key == place.file)
        else {
            return;
        };
        let Some(start) = self.rows.iter().position(|row| *row == Row::File(file)) else {
            return;
        };
        let rows = self.rows[start + 1..]
            .iter()
            .take_while(|row| !matches!(row, Row::File(_)))
            .count();
        self.list.scroll_to(ListOffset {
            item_ix: start + place.rows_in.min(rows),
            offset_in_item: place.offset,
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn top_row(&self) -> usize {
        self.list.logical_scroll_top().item_ix
    }

    #[cfg(test)]
    pub fn row_bounds(&self, row: usize) -> Option<Bounds<Pixels>> {
        self.list.bounds_for_item(row)
    }

    #[cfg(test)]
    pub fn scroll_to_row(&mut self, item_ix: usize, cx: &mut Context<Self>) {
        self.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(3.),
        });
        cx.notify();
    }

    fn anchor(&self) -> Option<Anchor> {
        let draft = self.draft.as_ref()?;
        if let Some((path, first, last)) = &draft.lost {
            let copy = |spot: &Spot| Spot {
                text: spot.text.clone(),
                ..*spot
            };
            return Some((path.clone(), copy(first), copy(last)));
        }
        let file = self.document.files.get(draft.file)?;
        let spot = |index: usize| {
            let line = file.lines.get(index)?;
            let before = line.new == 0;
            Some(Spot {
                before,
                number: if before { line.old } else { line.new },
                text: self.document.text(file, line).to_owned(),
            })
        };
        Some((file.path.clone(), spot(draft.first)?, spot(draft.last)?))
    }

    /// Puts the comment back on the lines of `anchor`, or on the nearest ones of its file.
    fn place_draft(&mut self, anchor: Option<Anchor>) {
        let (Some(draft), Some((path, first, last))) = (&mut self.draft, anchor) else {
            return;
        };
        let document = &self.document;
        let found = document.files.iter().position(|file| file.path == path);
        let found = found.and_then(|index| {
            let file = &document.files[index];
            let nearest = |spot: &Spot| {
                let lines = file.lines.iter().enumerate();
                let code =
                    lines.filter(|(_, it)| !matches!(it.kind, LineKind::Hunk | LineKind::Note));
                code.min_by_key(|(_, line)| {
                    let (own, other) = if spot.before {
                        (line.old, line.new)
                    } else {
                        (line.new, line.old)
                    };
                    let number = if own > 0 { own } else { other };
                    // Then the nearest line, one on the comment's side before another.
                    (
                        document.text(file, line) != spot.text,
                        number.abs_diff(spot.number),
                        own == 0,
                    )
                })
                .map(|(at, _)| at)
            };
            let last = nearest(&last)?;
            Some((index, nearest(&first)?.min(last), last))
        });
        match found {
            Some((file, first, last)) => {
                (draft.file, draft.first, draft.last) = (file, first, last);
                draft.lost = None;
                let file = &self.document.files[file];
                if self.is_collapsed(file) {
                    self.folds.insert(file.key.clone(), false);
                }
            }
            None => draft.lost = Some((path, first, last)),
        }
    }

    /// Whether a comment is being written, which another diff would throw away.
    pub fn is_writing(&self) -> bool {
        self.draft.is_some()
    }

    pub fn set_options(&mut self, options: DiffOptions, cx: &mut Context<Self>) {
        if options == self.options {
            return;
        }
        if options.collapsed != self.options.collapsed {
            self.folds.clear();
        }
        self.options = options;
        self.offset = 0.;
        self.lay_out(cx);
    }

    /// Unfolds a file and scrolls to it.
    pub fn reveal(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(file) = self
            .document
            .files
            .iter()
            .position(|file| file.path == path)
        else {
            return;
        };
        let key = self.document.files[file].key.clone();
        self.folds.insert(key, false);
        self.lay_out(cx);
        if let Some(item_ix) = self.rows.iter().position(|row| *row == Row::File(file)) {
            self.at = Some(item_ix);
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
        }
    }

    pub fn is_collapsed(&self, file: &File) -> bool {
        let all = if self.options.collapsed {
            DiffFoldOverride::Folded
        } else {
            DiffFoldOverride::Expanded
        };
        is_file_diff_collapsed(&file.key, Some(all), &self.folds, false)
    }

    /// Lays the rows out again and keeps the row at the top where it was, if it is still there.
    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top();
        let was = self.rows.get(top.item_ix).copied();
        let at = self.at.and_then(|at| self.rows.get(at).copied());
        let draft = self.draft.as_ref().filter(|draft| draft.lost.is_none());
        let draft = draft.map(|draft| (draft.file, draft.last));
        let hide_tests = self.options.hide_tests;
        let notes: Vec<_> = self
            .notes
            .iter()
            .map(|note| note_place(&self.document, note))
            .collect();
        let expands = self.can_expand();
        self.rows = rows(
            &self.document,
            self.options.split,
            expands,
            draft,
            &notes,
            |file| hide_tests && is_test_changed_file(&file.path),
            |file| self.is_collapsed(file),
        );
        self.list
            .reset_with_uniform_height(self.rows.len(), px(LINE_HEIGHT));
        self.selection = None;
        let place = |row: Option<Row>| {
            let row = row?;
            self.rows
                .iter()
                .position(|held| *held == row)
                .or_else(|| {
                    let line = row.lines().next()?;
                    self.rows.iter().position(|held| {
                        held.file() == row.file() && held.lines().any(|held| held == line)
                    })
                })
                .or_else(|| {
                    let file = Row::File(row.file()?);
                    self.rows.iter().position(|held| *held == file)
                })
        };
        let (item_ix, at) = (place(was), place(at));
        self.at = at;
        self.mark = None;
        if let Some(item_ix) = item_ix {
            self.list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: top.offset_in_item,
            });
        }
        cx.notify();
    }

    fn toggle_file(&mut self, file: usize, cx: &mut Context<Self>) {
        let Some(held) = self.document.files.get(file) else {
            return;
        };
        let (key, collapsed) = (held.key.clone(), !self.is_collapsed(held));
        self.folds.insert(key, collapsed);
        self.lay_out(cx);
    }

    fn select(&mut self, row: usize, extend: bool, cx: &mut Context<Self>) {
        self.mark = if extend { self.mark.or(self.at) } else { None };
        self.at = Some(row);
        self.list.scroll_to_reveal_item(row);
        cx.notify();
    }

    /// The marked lines: the file, and its first and last line. They end where the file does.
    fn marked(&self) -> Option<(usize, usize, usize)> {
        let at = self.at?;
        let file = self.rows.get(at)?.file()?;
        let from = self.mark.unwrap_or(at);
        let range = from.min(at)..=from.max(at);
        let lines = self.rows.get(range)?.iter();
        let mut lines = lines
            .filter(|row| row.file() == Some(file))
            .flat_map(|row| row.lines());
        let first = lines.next()?;
        let (first, last) = lines.fold((first, first), |(first, last), line| {
            (first.min(line), last.max(line))
        });
        Some((file, first, last))
    }

    fn write_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, first, last)) = self.marked() else {
            return;
        };
        self.write_comment_on(file, first, last, window, cx);
    }

    fn write_comment_on(
        &mut self,
        file: usize,
        first: usize,
        last: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let comments = self.on_comment.is_some() && !self.document.raw;
        let on_code = self
            .document
            .files
            .get(file)
            .is_some_and(|held| on_diff(&self.document, held, first, last, "").is_some());
        if !comments || !on_code {
            return;
        }
        let input = textarea_state(window, cx, strings::COMMENT_PLACEHOLDER);
        input.update(cx, |input, cx| input.focus(window, cx));
        let submit = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter {
                secondary: true, ..
            } = event
            {
                let post = this.post.as_ref().is_some_and(|post| post.first);
                this.send_comment(post, window, cx);
            }
        });
        self.draft = Some(Draft {
            file,
            first,
            last,
            lost: None,
            input,
            _submit: submit,
        });
        self.lay_out(cx);
        if let Some(row) = self.rows.iter().position(|row| *row == Row::Draft) {
            self.list.scroll_to_reveal_item(row);
        }
    }

    /// Lets a test comment on a view it did not build.
    #[cfg(test)]
    pub fn take_comments(&mut self) {
        self.on_comment = Some(Rc::new(|_, _, _| {}));
    }

    /// Writes a comment under a line of the first file that has it.
    #[cfg(test)]
    pub fn type_comment(
        &mut self,
        path: &str,
        line: usize,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = self.document.files.iter().position(|it| it.path == path);
        let (Some(file), text) = (file, text.to_owned()) else {
            return;
        };
        self.write_comment_on(file, line, line, window, cx);
        if let Some(draft) = &self.draft {
            draft
                .input
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
    }

    /// The comment being written, and the file and line text it is under while the diff has them.
    #[cfg(test)]
    pub fn typed(&self, cx: &App) -> Option<(String, Option<(String, String)>)> {
        let draft = self.draft.as_ref()?;
        let under = draft.lost.is_none().then(|| {
            let file = &self.document.files[draft.file];
            let line = &file.lines[draft.last];
            (file.path.clone(), self.document.text(file, line).to_owned())
        });
        Some((draft.input.read(cx).value().to_string(), under))
    }

    fn written(&self, cx: &App) -> Option<Comment> {
        let draft = self.draft.as_ref().filter(|draft| draft.lost.is_none())?;
        let file = self.document.files.get(draft.file)?;
        let text = draft.input.read(cx).value();
        on_diff(&self.document, file, draft.first, draft.last, &text)
    }

    fn refusal(&self, cx: &App) -> Option<SharedString> {
        (self.post.as_ref()?.refuses)(&self.written(cx)?, cx)
    }

    fn send_comment(&mut self, post: bool, window: &mut Window, cx: &mut Context<Self>) {
        let handler = if post {
            self.post.as_ref().map(|post| post.send.clone())
        } else {
            self.on_comment.clone()
        };
        let (Some(draft), Some(handler)) = (&self.draft, handler) else {
            return;
        };
        if draft.lost.is_some()
            || draft.input.read(cx).value().trim().is_empty()
            || post && self.refusal(cx).is_some()
        {
            return;
        }
        let comment = self.written(cx);
        self.close_draft(window, cx);
        if let Some(comment) = comment {
            handler(comment, window, cx);
        }
    }

    fn close_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = None;
        self.lay_out(cx);
        window.focus(&self.focus, cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if self.focus.is_focused(window)
            && keystroke.key.eq_ignore_ascii_case("c")
            && (modifiers.platform || modifiers.control)
        {
            if let Some(text) = self.selection_text() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                cx.stop_propagation();
            }
            return;
        }
        if !self.focus.is_focused(window)
            || modifiers.control
            || modifiers.alt
            || modifiers.platform
        {
            return;
        }
        if let Some(row) = step(&keystroke.key, self.at, self.rows.len()) {
            self.select(row, modifiers.shift, cx);
            cx.stop_propagation();
            return;
        }
        match keystroke.key.as_str() {
            "enter" | "space" => match self.at.and_then(|at| self.rows.get(at).copied()) {
                Some(Row::File(file)) => self.toggle_file(file, cx),
                Some(Row::Rest(file)) => self.expand(file, None, window, cx),
                Some(Row::Line { file, line }) if self.opens_lines(file, line) => {
                    self.expand(file, Some(line), window, cx);
                }
                Some(_) => self.write_comment(window, cx),
                None => return,
            },
            "left" => self.scroll_sideways(-HORIZONTAL_STEP, cx),
            "right" => self.scroll_sideways(HORIZONTAL_STEP, cx),
            "escape" if self.mark.is_some() || self.selection.is_some() => {
                self.mark = None;
                self.selection = None;
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn scroll_sideways(&mut self, by: f32, cx: &mut Context<Self>) {
        if self.options.wrap || by == 0. {
            return;
        }
        let columns = self
            .document
            .files
            .iter()
            .filter(|file| !self.is_collapsed(file))
            .map(|file| file.columns.min(LONGEST_LINE as u32))
            .max()
            .unwrap_or(0);
        let widest = columns as f32 * code_column(Theme::installed(cx));
        let next = (self.offset + by).clamp(0., widest);
        if next != self.offset {
            self.offset = next;
            cx.notify();
        }
    }

    /// Whether the row at `line` stands for lines that can be shown.
    fn opens_lines(&self, file: usize, line: usize) -> bool {
        let held = self.document.files.get(file);
        self.can_expand()
            && held.is_some_and(|held| {
                held.lines
                    .get(line)
                    .is_some_and(|it| it.kind == LineKind::Hunk)
                    && Document::left_out(held, line) > 0
            })
    }

    fn row(&self, index: usize, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index).copied() else {
            return div().into_any_element();
        };
        let marked = self.is_marked(index);
        match row {
            Row::File(file) => self.file_row(("diff-file", file).into(), file, look, cx),
            Row::Rest(file) => div()
                .id(("diff-rest", file))
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .h(px(SEPARATOR_HEIGHT))
                .bg(look.theme.colors.foreground.opacity(0.03))
                .cursor_pointer()
                .role(Role::Button)
                .aria_label(strings::SHOW_REST)
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(px(14.))
                        .text_color(look.theme.colors.muted_foreground),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.expand(file, None, window, cx);
                }))
                .into_any_element(),
            Row::NoLines(file) => {
                let held = self.document.files.get(file);
                let binary = held.is_some_and(|it| it.binary);
                let fetch = held.and_then(|it| self.patches.get(&it.key));
                if let (Some(held), Some(Fetch::Failed)) = (held, fetch) {
                    let key = held.key.clone();
                    return div()
                        .px_3()
                        .py_1()
                        .child(
                            Button::new(format!("diff-retry-patch-{file}"))
                                .label(strings::RETRY_PATCH)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::GhostMuted)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.retry_patch(&key, cx)),
                                ),
                        )
                        .into_any_element();
                }
                let loading = matches!(fetch, Some(Fetch::Needed | Fetch::Asked));
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(look.theme.colors.muted_foreground)
                    .child(if loading {
                        strings::LOADING_PATCH
                    } else if binary {
                        strings::BINARY
                    } else {
                        strings::NO_LINES
                    })
                    .into_any_element()
            }
            Row::Note(note) => match (self.notes.get(note), self.note_view.clone()) {
                (Some(note), Some(view)) => div()
                    .font_family(look.theme.typography.interface_font_family.clone())
                    .px_3()
                    .py_2()
                    .child(view(&note.key, cx))
                    .into_any_element(),
                _ => div().into_any_element(),
            },
            Row::Draft => self.draft_row(look, cx),
            Row::Line { file, line } => {
                let Some((held, shown)) = self.line(file, line) else {
                    return div().into_any_element();
                };
                if matches!(shown.kind, LineKind::Hunk | LineKind::Note) {
                    let row = self.hunk_row(index, held, line, marked, look);
                    if !self.opens_lines(file, line) {
                        return row.into_any_element();
                    }
                    return row
                        .cursor_pointer()
                        .role(Role::Button)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.expand(file, Some(line), window, cx);
                        }))
                        .into_any_element();
                }
                let selected = self.is_code_selected(index);
                self.code_row(index, marked, look)
                    .child(self.gutter(index, line, shown, false, look, cx))
                    .child(self.code(held, shown, look, cx, index, false, selected))
                    .into_any_element()
            }
            Row::Pair { file, old, new } => {
                let half = |line: Option<usize>, before: bool, cx: &mut Context<Self>| {
                    let half = div().flex().flex_1().min_w_0().overflow_hidden();
                    let Some((line, (held, shown))) =
                        line.and_then(|line| Some((line, self.line(file, line)?)))
                    else {
                        return half.bg(look.theme.colors.foreground.opacity(0.1));
                    };
                    let id = index * 2 + usize::from(!before);
                    let selected = self.is_code_selected(index);
                    half.child(self.gutter(id, line, shown, before, look, cx))
                        .child(self.code(held, shown, look, cx, index, before, selected))
                };
                self.code_row(index, marked, look)
                    .child(
                        half(old, true, cx)
                            .border_r_1()
                            .border_color(look.theme.colors.border),
                    )
                    .child(half(new, false, cx))
                    .into_any_element()
            }
        }
    }

    fn line(&self, file: usize, line: usize) -> Option<(&File, &Line)> {
        let file = self.document.files.get(file)?;
        Some((file, file.lines.get(line)?))
    }

    fn is_marked(&self, index: usize) -> bool {
        let Some(at) = self.at else {
            return false;
        };
        let from = self.mark.unwrap_or(at);
        (from.min(at)..=from.max(at)).contains(&index)
    }

    fn code_row(&self, index: usize, marked: bool, look: &Look) -> Stateful<Div> {
        div()
            .id(("diff-row", index))
            .flex()
            .w_full()
            .min_h(px(LINE_HEIGHT))
            .line_height(px(LINE_HEIGHT))
            .font_family(look.font.clone())
            .text_size(look.theme.typography.code_size)
            .when(marked, |row| {
                row.border_l_2().border_color(look.theme.colors.ring)
            })
    }

    fn hunk_row(
        &self,
        index: usize,
        file: &File,
        line: usize,
        marked: bool,
        look: &Look,
    ) -> Stateful<Div> {
        let Some(held) = file.lines.get(line) else {
            return div().id(("diff-row", index));
        };
        let text = if held.kind == LineKind::Hunk {
            match Document::left_out(file, line) {
                1 => strings::ONE_UNCHANGED.into(),
                count => strings::UNCHANGED
                    .replace("{count}", &count.to_string())
                    .into(),
            }
        } else {
            shown_text(self.document.text(file, held))
        };
        let theme = &look.theme;
        div()
            .id(("diff-row", index))
            .flex()
            .items_center()
            .w_full()
            .h(px(SEPARATOR_HEIGHT))
            .pl(px(look.number_width + BAR_WIDTH + 8.))
            .when(marked, |row| {
                row.border_l_2().border_color(theme.colors.ring)
            })
            .bg(theme.colors.foreground.opacity(0.03))
            .text_size(theme.typography.text_2xs)
            .text_color(theme.colors.foreground.opacity(0.5))
            .child(div().min_w_0().truncate().child(text))
    }

    /// The bar and the line number. A click comments on the line, with Shift on all from the
    /// line before.
    fn gutter(
        &self,
        id: usize,
        line: usize,
        shown: &Line,
        before: bool,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &look.theme;
        let (bar, color, kind) = match shown.kind {
            LineKind::Added => (
                theme.diff.addition,
                theme.diff.addition_foreground,
                strings::ADDED,
            ),
            LineKind::Removed => (
                theme.diff.deletion,
                theme.diff.deletion_foreground,
                strings::REMOVED,
            ),
            _ => (theme.colors.transparent, theme.colors.muted_foreground, ""),
        };
        let can_comment = self.on_comment.is_some() && !self.document.raw;
        let row = if self.options.split { id / 2 } else { id };
        let number = shown.number(before);
        let label = strings::COMMENT_ON_LINE.replace("{line}", &number.to_string());
        div()
            .id(("diff-gutter", id))
            .flex()
            .flex_none()
            .bg(tint(shown.kind, true, theme))
            .text_color(color)
            .child(div().flex_none().w(px(BAR_WIDTH)).bg(bar))
            .child(
                div()
                    .flex_none()
                    .w(px(look.number_width))
                    .pr_2()
                    .text_right()
                    .child(number.to_string()),
            )
            .when(can_comment, |gutter| {
                gutter
                    .role(Role::Button)
                    .aria_label(format!("{kind} {label}").trim().to_owned())
                    .cursor_pointer()
                    .hover(|gutter| gutter.bg(theme.colors.accent))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        let extend = event.modifiers().shift && this.at.is_some();
                        this.select(row, extend, cx);
                        if extend {
                            this.write_comment(window, cx);
                        } else if let Some(file) = this.rows.get(row).and_then(|row| row.file()) {
                            this.write_comment_on(file, line, line, window, cx);
                        }
                    }))
            })
            .into_any_element()
    }

    fn code(
        &self,
        file: &File,
        line: &Line,
        look: &Look,
        cx: &mut Context<Self>,
        row: usize,
        before: bool,
        selected: bool,
    ) -> AnyElement {
        let text = shown_text(self.document.text(file, line));
        // The web colours a diff with the theme of its code blocks.
        let dark = look.theme.appearance == Appearance::Dark;
        let ending = file.path.rsplit(['.', '/']).next().unwrap_or_default();
        let spans = cx
            .try_global::<Syntax>()
            .map(|syntax| syntax.spans(ending, &text, dark))
            .unwrap_or_default();
        let text = StyledText::new(text).with_highlights(spans.iter().cloned());
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .px_2()
            .bg(if selected {
                look.theme.colors.foreground.opacity(0.16)
            } else {
                tint(line.kind, false, &look.theme)
            })
            .text_color(look.theme.colors.code_foreground)
            .on_mouse_down(
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if event.button != MouseButton::Left {
                        return;
                    }
                    window.focus(&this.focus, cx);
                    this.selection = Some(CodeSelection {
                        anchor_row: row,
                        anchor_before: before,
                        focus_row: row,
                        focus_before: before,
                        dragging: true,
                    });
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                if let Some(selection) = &mut this.selection
                    && selection.dragging
                    && (selection.focus_row != row || selection.focus_before != before)
                {
                    selection.focus_row = row;
                    selection.focus_before = before;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| {
                    if let Some(selection) = &mut this.selection {
                        selection.dragging = false;
                    }
                }),
            )
            .child(if self.options.wrap {
                div().w_full().child(text)
            } else {
                div()
                    .relative()
                    .left(px(-self.offset))
                    .whitespace_nowrap()
                    .child(text)
            })
            .into_any_element()
    }

    fn is_code_selected(&self, row: usize) -> bool {
        let Some(selection) = self.selection else {
            return false;
        };
        let (from, to) = (
            selection.anchor_row.min(selection.focus_row),
            selection.anchor_row.max(selection.focus_row),
        );
        (from..=to).contains(&row)
    }

    /// The selected code lines without gutters or diff markers, in row order.
    fn selection_text(&self) -> Option<String> {
        let selection = self.selection?;
        let from = selection.anchor_row.min(selection.focus_row);
        let to = selection.anchor_row.max(selection.focus_row);
        let mut lines = Vec::new();
        for index in from..=to {
            match self.rows.get(index).copied() {
                Some(Row::Line { file, line }) => {
                    let Some((held, shown)) = self.line(file, line) else {
                        continue;
                    };
                    if matches!(shown.kind, LineKind::Hunk | LineKind::Note) {
                        continue;
                    }
                    lines.push(line_text(self.document.text(held, shown)));
                }
                Some(Row::Pair { file, old, new }) => {
                    let before = if selection.anchor_row <= selection.focus_row {
                        selection.anchor_before
                    } else {
                        selection.focus_before
                    };
                    let chosen = match (old, new) {
                        (Some(old), Some(new)) => Some(if before { old } else { new }),
                        (Some(old), None) => Some(old),
                        (None, Some(new)) => Some(new),
                        (None, None) => None,
                    };
                    let Some(line) = chosen else {
                        continue;
                    };
                    let Some((held, shown)) = self.line(file, line) else {
                        continue;
                    };
                    if matches!(shown.kind, LineKind::Hunk | LineKind::Note) {
                        continue;
                    }
                    lines.push(line_text(self.document.text(held, shown)));
                }
                _ => {}
            }
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    fn file_row(
        &self,
        id: ElementId,
        index: usize,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(file) = self.document.files.get(index) else {
            return div().into_any_element();
        };
        let theme = &look.theme;
        let collapsed = self.is_collapsed(file);
        let focused = self
            .at
            .and_then(|at| self.rows.get(at))
            .is_some_and(|row| *row == Row::File(index));
        let path = file.path.clone();
        let name = path.clone();
        let toggle = if collapsed {
            strings::EXPAND_FILE
        } else {
            strings::COLLAPSE_FILE
        };
        let open = self.on_open_file.clone();
        let copied = path.clone();
        let fetch = self.patches.get(&file.key).copied();
        let key = file.key.clone();
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .h(px(FILE_HEIGHT))
            .px_2()
            .pr_3()
            .bg(theme.colors.background)
            .border_1()
            .border_color(if focused {
                theme.colors.ring
            } else {
                theme.colors.transparent
            })
            .text_xs()
            .child(
                IconButton::new(
                    format!("diff-fold-{index}"),
                    if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    },
                )
                .label(toggle.replace("{path}", &path))
                .size(ButtonSize::IconMicro)
                .variant(ButtonVariant::GhostMuted)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_file(index, cx))),
            )
            .child(
                Icon::new(change_icon(file.change))
                    .size(px(16.))
                    .flex_none()
                    .text_color(change_color(file.change, theme)),
            )
            .when_some(file.previous.clone(), |row, previous| {
                row.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.colors.muted_foreground)
                        .child(previous),
                )
                .child(
                    Icon::new(IconName::ArrowRight)
                        .size(px(12.))
                        .flex_none()
                        .text_color(theme.colors.muted_foreground),
                )
            })
            .child(
                div()
                    .id(("diff-name", index))
                    .min_w_0()
                    .truncate()
                    .text_color(theme.colors.code_foreground)
                    .map(|part| match open {
                        Some(open) => part
                            .control(Role::Link, name.clone(), cx)
                            .hover(|part| part.text_color(theme.colors.primary))
                            .on_click(move |_, window, cx| open(&path, window, cx)),
                        None => part,
                    })
                    .child(name),
            )
            .child(
                IconButton::new(format!("diff-copy-{index}"), IconName::Copy)
                    .label(strings::COPY_PATH)
                    .tooltip(strings::COPY_PATH)
                    .size(ButtonSize::IconMicro)
                    .variant(ButtonVariant::GhostMuted)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                    }),
            )
            .when(fetch == Some(Fetch::Failed), |row| {
                row.child(
                    IconButton::new(format!("diff-retry-{index}"), IconName::RefreshCw)
                        .label(strings::RETRY_PATCH)
                        .tooltip(strings::RETRY_PATCH)
                        .size(ButtonSize::IconMicro)
                        .variant(ButtonVariant::GhostMuted)
                        .on_click(cx.listener(move |this, _, _, cx| this.retry_patch(&key, cx))),
                )
            })
            .when(fetch == Some(Fetch::Read { cut: true }), |row| {
                row.child(
                    IconButton::new(format!("diff-cut-{index}"), IconName::Info)
                        .label(strings::PARTIAL_PATCH)
                        .tooltip(strings::PARTIAL_FILE)
                        .size(ButtonSize::IconMicro)
                        .variant(ButtonVariant::GhostMuted),
                )
            })
            .child(div().flex_1())
            .child(file_stat(file, look))
            .children(self.file_extra.as_ref().map(|extra| extra(file, cx)))
            .into_any_element()
    }

    fn draft_row(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let Some(draft) = &self.draft else {
            return div().into_any_element();
        };
        let theme = &look.theme;
        let gone = draft.lost.as_ref().map(|(path, ..)| {
            let listed = self.document.files.iter().any(|file| file.path == *path);
            let text = if listed {
                strings::COMMENT_LINES_GONE
            } else {
                strings::COMMENT_FILE_GONE
            };
            text.replace("{path}", path)
        });
        let is_lost = gone.is_some();
        div()
            .id("diff-comment")
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_draft(window, cx);
                }
            }))
            .children(gone.map(|text| {
                div()
                    .id("diff-comment-gone")
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(text)
                    .test_support()
            }))
            .child(
                TextareaField::new("diff-comment-text", draft.input.clone())
                    .height(px(72.))
                    .aria_label(strings::COMMENT),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.typography.text_3xs)
                            .text_color(theme.colors.muted_foreground.opacity(0.7))
                            .when(!is_lost, |hint| hint.child(strings::COMMENT_HINT)),
                    )
                    .child(
                        Button::new("diff-comment-cancel")
                            .label(strings::CANCEL)
                            .size(ButtonSize::Xs)
                            .variant(ButtonVariant::GhostMuted)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_draft(window, cx)),
                            ),
                    )
                    .children((!is_lost).then(|| {
                        Button::new("diff-comment-send")
                            .label(self.comment_label)
                            .size(ButtonSize::Xs)
                            .when(self.post.as_ref().is_some_and(|it| it.first), |button| {
                                button.variant(ButtonVariant::Outline)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.send_comment(false, window, cx);
                            }))
                    }))
                    .children(self.post.as_ref().filter(|_| !is_lost).map(|post| {
                        let refusal = self.refusal(cx);
                        let button = Button::new("diff-comment-post")
                            .label(post.label)
                            .size(ButtonSize::Xs)
                            .disabled(refusal.is_some())
                            .when(!post.first, |button| button.variant(ButtonVariant::Outline))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.send_comment(true, window, cx);
                            }));
                        div().id("diff-comment-post-hint").child(button).when_some(
                            refusal,
                            |button, why| {
                                button.tooltip(move |window, cx| {
                                    Tooltip::new(why.clone()).build(window, cx)
                                })
                            },
                        )
                    })),
            )
            .into_any_element()
    }
}

/// What every row of one frame shares.
struct Look {
    theme: Theme,
    font: SharedString,
    number_width: f32,
}

/// Mixes the change into the code surface as `DIFF_SURFACE_THEME_UNSAFE_CSS` does.
fn tint(kind: LineKind, gutter: bool, theme: &Theme) -> Hsla {
    let strength = match (theme.appearance == Appearance::Dark, gutter) {
        (false, false) => 0.5,
        (false, true) => 0.65,
        (true, false) => 0.3,
        (true, true) => 0.4,
    };
    match kind {
        LineKind::Added => theme.diff.addition.opacity(strength),
        LineKind::Removed => theme.diff.deletion.opacity(strength),
        _ => theme.colors.foreground.opacity(0.03),
    }
}

pub fn change_color(change: Change, theme: &Theme) -> Hsla {
    match change {
        Change::Added => theme.diff.added_icon,
        Change::Deleted => theme.diff.deletion_foreground,
        Change::Modified | Change::Renamed => theme.diff.modified_icon,
    }
}

fn change_icon(change: Change) -> AssetIcon {
    match change {
        Change::Added => AssetIcon::SquarePlus,
        Change::Deleted => AssetIcon::SquareMinus,
        Change::Modified => AssetIcon::SquareDot,
        Change::Renamed => AssetIcon::SquareArrowRight,
    }
}

/// The counts at the end of a file's row, in the order of the web's diff library.
fn file_stat(file: &File, look: &Look) -> Div {
    let (added, removed) = (file.added, file.removed);
    let count = |color: Hsla, text: String| div().text_color(color).child(text);
    let diff = &look.theme.diff;
    div()
        .flex()
        .flex_none()
        .gap_1()
        .font_family(look.font.clone())
        .text_size(look.theme.typography.text_2xs)
        .when(removed > 0 || added == 0, |counts| {
            counts.child(count(diff.deletion_foreground, format!("-{removed}")))
        })
        .when(added > 0 || removed == 0, |counts| {
            counts.child(count(diff.addition_foreground, format!("+{added}")))
        })
}

/// `+12 -3`
pub fn stat(added: u64, removed: u64, font: SharedString, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .gap_1()
        .font_family(font)
        .text_size(theme.typography.text_2xs)
        .child(
            div()
                .text_color(theme.diff.addition_foreground)
                .child(format!("+{added}")),
        )
        .child(
            div()
                .text_color(theme.diff.deletion_foreground)
                .child(format!("-{removed}")),
        )
}

/// The line with its tabs as spaces, cut when it is very long.
fn line_text(text: &str) -> String {
    text.trim_end_matches(['\r', '\n']).to_owned()
}

fn shown_text(text: &str) -> SharedString {
    let mut shown = String::with_capacity(text.len().min(LONGEST_LINE) + 4);
    for (index, character) in text.chars().enumerate() {
        if index == LONGEST_LINE {
            shown.push('…');
            break;
        }
        match character {
            '\t' => shown.push_str("    "),
            // One row is one line, whatever the text holds.
            '\r' | '\n' => {}
            other => shown.push(other),
        }
    }
    shown.into()
}

impl Focusable for DiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let column = code_column(&theme);
        let digits = self.document.last_line_number.max(1).ilog10() + 1;
        let look = Rc::new(Look {
            font: code_font(cx),
            number_width: digits.max(3) as f32 * column + 8.,
            theme,
        });
        // The name of the file at the top stays in sight while its lines scroll by.
        let top = self.list.logical_scroll_top();
        let above = match self.rows.get(top.item_ix) {
            Some(Row::File(_)) if top.offset_in_item <= px(0.) => None,
            Some(Row::File(file)) if self.is_collapsed(&self.document.files[*file]) => None,
            Some(row) if !self.document.raw => row.file(),
            _ => None,
        };
        let held = above.map(|file| self.file_row("diff-file-above".into(), file, &look, cx));
        let row_look = Rc::clone(&look);
        let lost = self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.lost.is_some());
        let lost = lost.then(|| self.draft_row(&look, cx));
        div()
            .id("diff")
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(LINE_HEIGHT));
                this.scroll_sideways(-f32::from(delta.x), cx);
            }))
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(look.theme.colors.background)
            .child(
                list(
                    self.list.clone(),
                    cx.processor(move |this, index, window, cx| {
                        let file = this.rows.get(index).and_then(|row: &Row| row.file());
                        if let Some(file) = file {
                            this.want_patch(file, window, cx);
                        }
                        this.row(index, &row_look, cx)
                    }),
                )
                .size_full()
                .min_h(crate::ui::LEAST_LIST_HEIGHT),
            )
            .when_some(held, |view, file| {
                view.child(div().absolute().top_0().left_0().right_0().child(file))
            })
            .vertical_scrollbar(&self.list)
            .when_some(lost, |view, comment| {
                let strip = div().absolute().bottom_0().left_0().right_0();
                let strip = strip.border_t_1().border_color(look.theme.colors.border);
                view.child(strip.bg(look.theme.colors.background).child(comment))
            })
    }
}
