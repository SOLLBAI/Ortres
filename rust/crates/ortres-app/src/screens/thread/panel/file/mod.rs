//! One opened file: its text to read and edit, or the view that fits its kind
//! (`apps/web/src/components/files/FilePreviewPanel.tsx`).

mod comment;
pub mod document;
mod lines;
mod load;
pub mod media;
mod save;
mod strings;
pub mod table;

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::HashMap;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::input::{Editor, EditorState, InputEvent, Position};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use self::comment::{FileDraft, Marked, Marks, Sent};
use self::document::DocumentView;
use self::lines::{Lines, LinesView};
use self::load::{Content, Kind, Place, attachment, read, show};
use self::media::ImageView;
use self::save::Saves;
use self::table::TableView;
use self::table::notebook::NotebookView;
use super::shared::Folder;
use super::shared::{
    READ_FILES, WRITE_FILES, failed, folder, is_absolute, is_connected, loading, may, message,
    notice, preference, tool_button, toolbar,
};
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::diff::strings as diff_strings;
use crate::theme::Theme;
use crate::ui::Failed;
use crate::ui::markdown::{MarkdownOptions, markdown_view};

pub const SCREEN_ID: &str = "D2";
pub const IMPLEMENTED: bool = true;

const SAVE_AFTER: Duration = Duration::from_millis(500);
const COPIED_FOR: Duration = Duration::from_secs(2);

/// A file is a tab of the thread page, so its address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// Each file has a tab of its own, which [`open`] makes.
pub fn part(_: &Entity<ThreadContext>, _: &mut Window, _: &mut App) -> Option<AnyView> {
    None
}

pub use self::load::attachment_path;

/// The view of the file at `path`, scrolled to `line`, which counts from 1.
pub fn open(
    context: &Entity<ThreadContext>,
    path: &str,
    line: Option<u32>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<FileView> {
    let context = context.clone();
    let path = path.to_owned();
    cx.new(|cx| FileView::new(context, path, line, window, cx))
}

enum Body {
    /// Nothing was asked for: there is no folder or connection yet.
    Idle,
    Loading,
    Failed(String),
    Text(Entity<EditorState>),
    Long(Entity<LinesView>),
    Image(Entity<ImageView>),
    Table {
        table: Entity<TableView>,
        source: Entity<LinesView>,
    },
    Notebook(Entity<NotebookView>),
    Outside(Entity<DocumentView>),
}

pub struct FileView {
    context: Entity<ThreadContext>,
    path: String,
    project: String,
    place: Option<Place>,
    /// Whose server the file is on: a late write must not reach another one.
    environment: Option<String>,
    body: Body,
    /// Counts requests, so a late answer cannot replace a newer one.
    request: u64,
    line: Option<u32>,
    comment: Option<FileDraft>,
    sent: Vec<Sent>,
    marked: Marked,
    /// The editor's row under the pointer, and where the editor is.
    pointed: Option<usize>,
    editor_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Shows the text of a table, or the rendered form of Markdown.
    other_mode: bool,
    /// The text as the server has it.
    saved: String,
    saved_hash: Option<String>,
    conflict: bool,
    saves: Saves,
    save: Option<Task<()>>,
    could_write: bool,
    copied: Option<Task<()>>,
    explorer: Option<AnyView>,
    show_explorer: bool,
    markdown_scroll: ScrollHandle,
    window: AnyWindowHandle,
    typed: Option<Subscription>,
    _subscriptions: [Subscription; 2],
}

/// Text that no server has confirmed, of files that are not open. The file takes it back when
/// it is opened again (`getUnsavedProjectFileQueryData`).
#[derive(Default)]
struct Drafts(HashMap<DraftKey, String>);

impl Global for Drafts {}

/// The open files, so that quitting can wait for their writes.
#[derive(Default)]
struct Views(Vec<WeakEntity<FileView>>);

impl Global for Views {}

/// How long a quit waits for files to reach the server.
const QUIT_WAIT: Duration = Duration::from_secs(3);
const QUIT_LOOK: Duration = Duration::from_millis(50);

fn views(cx: &mut App) -> Vec<Entity<FileView>> {
    let views = &mut cx.default_global::<Views>().0;
    views.retain(|view| view.upgrade().is_some());
    views.iter().filter_map(WeakEntity::upgrade).collect()
}

/// Whether an edit of some file is not on its server yet.
pub fn pending(cx: &mut App) -> bool {
    let left = cx.try_global::<Drafts>().is_some_and(|it| !it.0.is_empty());
    left || views(cx).iter().any(|view| view.read(cx).saves.is_dirty())
}

/// Writes every edit now. `false` when one could not be written, or takes too long.
pub fn flush(cx: &mut App) -> Task<bool> {
    for view in views(cx) {
        view.update(cx, |view, cx| {
            view.save = None;
            view.write(cx);
        });
    }
    let drafts = cx.default_global::<Drafts>().0.clone();
    let mut sent = drafts.into_iter();
    let sent: Vec<Task<bool>> = sent
        .by_ref()
        .map(|(key, text)| send(key, text, cx))
        .collect();
    cx.spawn(async move |cx| {
        let mut written = true;
        let mut waited = Duration::ZERO;
        loop {
            // A view writes the next text by itself once the one before is there.
            let (mut is_busy, mut has_failed) = (false, false);
            cx.update(|cx| {
                for view in views(cx) {
                    let saves = &view.read(cx).saves;
                    is_busy |= saves.is_writing();
                    has_failed |= saves.is_dirty() && !saves.is_writing();
                }
            });
            if has_failed {
                return false;
            }
            if !is_busy {
                break;
            }
            if waited >= QUIT_WAIT {
                return false;
            }
            cx.background_executor().timer(QUIT_LOOK).await;
            waited += QUIT_LOOK;
        }
        for sent in sent {
            let limit = cx.background_executor().timer(QUIT_WAIT);
            written &= first(sent, limit).await;
        }
        written
    })
}

/// `false` when `limit` ends before `sent` does.
async fn first(mut sent: Task<bool>, mut limit: Task<()>) -> bool {
    std::future::poll_fn(|cx| {
        if let Poll::Ready(written) = Pin::new(&mut sent).poll(cx) {
            return Poll::Ready(written);
        }
        Pin::new(&mut limit).poll(cx).map(|()| false)
    })
    .await
}

/// Writes the text of a file that is not open, and forgets it once the server has it.
fn send(key: DraftKey, text: String, cx: &mut App) -> Task<bool> {
    let (environment, cwd, path) = key.clone();
    let payload = write_request(&cwd, &path, &text);
    let written = live::request(cx, move |data| async move {
        let environment = environment.as_deref();
        data.call(environment, "projects.writeFile", payload).await
    });
    cx.spawn(async move |cx| {
        if written.await.is_err() {
            return false;
        }
        cx.update(|cx| {
            let drafts = &mut cx.default_global::<Drafts>().0;
            if drafts.get(&key) == Some(&text) {
                drafts.remove(&key);
            }
        });
        true
    })
}

/// The server, the folder and the path in it.
type DraftKey = (Option<String>, String, String);

impl FileView {
    pub fn new(
        context: Entity<ThreadContext>,
        path: String,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let follow = cx.observe_in(&context, window, |this, _, window, cx| {
            this.follow(window, cx);
        });
        let closed = cx.on_release(|this, cx| this.leave(cx));
        let mut this = Self {
            context,
            path,
            project: String::new(),
            place: None,
            environment: None,
            body: Body::Idle,
            request: 0,
            line,
            comment: None,
            sent: Vec::new(),
            marked: Marked::default(),
            pointed: None,
            editor_bounds: Rc::default(),
            other_mode: false,
            saved: String::new(),
            saved_hash: None,
            conflict: false,
            saves: Saves::default(),
            save: None,
            could_write: false,
            copied: None,
            explorer: None,
            show_explorer: false,
            markdown_scroll: ScrollHandle::new(),
            window: window.window_handle(),
            typed: None,
            _subscriptions: [follow, closed],
        };
        this.follow(window, cx);
        let view = cx.weak_entity();
        cx.default_global::<Views>().0.push(view);
        this
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let context = self.context.read(cx);
        let is_attachment = attachment(&self.path).is_some();
        // An attachment is not in the thread's folder.
        let folder = match is_attachment {
            true => Some(Folder {
                cwd: String::new(),
                project: String::new(),
            }),
            false => folder(context, cx),
        };
        let place = folder.and_then(|folder| {
            self.project = folder.project;
            Some(Place {
                thread_id: context.work_id()?.to_owned(),
                cwd: folder.cwd,
                path: self.path.clone(),
            })
        });
        let can_read = is_connected(cx) && may(READ_FILES, cx);
        let environment = Live::get(cx)
            .and_then(Live::data)
            .and_then(|data| data.active_id());
        if place.is_some() && place != self.place && can_read {
            self.leave(cx);
            self.saves = Saves::default();
            self.save = None;
            self.place = place;
            self.environment = environment;
            self.body = Body::Loading;
            self.load(cx);
        } else if self.place.is_some()
            && can_read
            && !is_attachment
            && !self.saves.is_dirty()
            && !self.conflict
        {
            self.load(cx);
        }
        self.apply_access(window, cx);
        cx.notify();
    }

    fn draft_key(&self) -> Option<DraftKey> {
        let place = self.place.as_ref()?;
        let environment = self.environment.clone();
        Some((environment, place.cwd.clone(), place.path.clone()))
    }

    /// Writes what the server does not have yet, and keeps it until the server says so.
    fn leave(&mut self, cx: &mut App) {
        let Some(key) = self.draft_key() else {
            return;
        };
        let Some(text) = self.saves.close() else {
            return;
        };
        cx.default_global::<Drafts>()
            .0
            .insert(key.clone(), text.clone());
        send(key, text, cx).detach();
    }

    /// Shows a recorded file, for pictures.
    pub(super) fn show_recorded(
        &mut self,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project = "shop".to_owned();
        self.place = Some(Place {
            thread_id: "recorded".to_owned(),
            cwd: "/work/shop".to_owned(),
            path: self.path.clone(),
        });
        let content = match Kind::of(&self.path) {
            Kind::Image(format) => Content::Image { bytes, format },
            Kind::Outside(media) => Content::Outside(media, Some(Arc::new(bytes))),
            kind => show(kind, String::from_utf8_lossy(&bytes).into_owned(), false),
        };
        self.show(content, window, cx);
    }

    fn can_edit(&self, cx: &App) -> bool {
        !is_absolute(&self.path) && attachment(&self.path).is_none() && may(WRITE_FILES, cx)
    }

    /// Follows the permission and the wrapping of lines.
    fn apply_access(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (readonly, wrap) = (!self.can_edit(cx), wraps(cx));
        if let Body::Text(editor) = &self.body {
            editor.update(cx, |editor, cx| {
                editor.set_readonly(readonly, cx);
                editor.set_soft_wrap(wrap, window, cx);
            });
        }
        // A failed write is not repeated on every change of the thread, only when access returns.
        let can_write = !readonly && is_connected(cx);
        if can_write && !self.could_write && self.save.is_none() {
            self.write(cx);
        }
        self.could_write = can_write;
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.place.clone() else {
            return;
        };
        self.request += 1;
        let request = self.request;
        live::run(
            cx,
            move |data| async move { Ok(read(data, place).await) },
            move |this, answer, cx| {
                if this.request != request {
                    return;
                }
                match answer {
                    Ok(Ok(content)) => {
                        // An editor needs the window, which a finished request does not have.
                        let (view, window) = (cx.weak_entity(), this.window);
                        cx.defer(move |cx| {
                            let _ = window.update(cx, |_, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.show(content, window, cx);
                                    cx.notify();
                                })
                            });
                        });
                    }
                    Ok(Err(error)) => this.fail(error),
                    Err(error) => this.fail(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    /// Keeps what is shown already: a file that was read once is better than an error.
    fn fail(&mut self, error: String) {
        if matches!(self.body, Body::Idle | Body::Loading | Body::Failed(_)) {
            self.body = Body::Failed(error);
        }
    }

    fn show(&mut self, content: Content, window: &mut Window, cx: &mut Context<Self>) {
        let Some(place) = self.place.clone() else {
            return;
        };
        // Replacing an unchanged view would lose its place, zoom and order.
        if self.shows(&content, cx) {
            return;
        }
        self.body = match content {
            Content::Text { text, hash } => {
                if let Body::Text(editor) = &self.body {
                    // Someone may have typed while the file was read again.
                    if !self.saves.is_dirty() && text != self.saved {
                        self.saved.clone_from(&text);
                        self.saved_hash = hash;
                        editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                    }
                    return;
                }
                self.saved.clone_from(&text);
                self.saved_hash = hash;
                let draft = self.draft_key().filter(|_| self.can_edit(cx));
                let draft = draft.and_then(|key| cx.default_global::<Drafts>().0.remove(&key));
                let draft = draft.filter(|draft| *draft != self.saved);
                if let Some(draft) = &draft {
                    self.saves.edited(draft.clone());
                }
                Body::Text(self.editor(draft.unwrap_or(text), window, cx))
            }
            Content::Long(lines) => Body::Long(self.lines(lines, cx)),
            Content::Table { sheet, source } => {
                let lines = Arc::new(Lines::new(source));
                Body::Table {
                    table: cx.new(|cx| TableView::new(sheet, cx)),
                    source: self.lines(lines, cx),
                }
            }
            Content::Notebook(notebook) => {
                Body::Notebook(cx.new(|cx| NotebookView::new(notebook, cx)))
            }
            Content::Image { bytes, format } => {
                Body::Image(cx.new(|cx| ImageView::new(place, format, bytes, cx)))
            }
            Content::Outside(media, bytes) => {
                let page = self.web_page(cx);
                Body::Outside(cx.new(|cx| DocumentView::new(place, media, bytes, page, cx)))
            }
        };
        if let Some(line) = self.line.take() {
            self.reveal(line, window, cx);
        }
        if let Body::Long(lines) = &self.body {
            let focus = lines.read(cx).focus_handle();
            window.focus(&focus, cx);
        }
        // A draft that was taken back is written at once.
        self.write(cx);
    }

    fn shows(&self, content: &Content, cx: &App) -> bool {
        match (&self.body, content) {
            (Body::Long(view), Content::Long(lines)) => view.read(cx).text() == lines.text(),
            (Body::Table { source: view, .. }, Content::Table { source, .. }) => {
                view.read(cx).text() == source
            }
            (Body::Notebook(view), Content::Notebook(notebook)) => {
                view.read(cx).notebook() == notebook.as_ref()
            }
            (Body::Image(view), Content::Image { bytes, .. }) => view.read(cx).bytes() == bytes,
            (Body::Outside(view), Content::Outside(media, bytes)) => {
                view.read(cx).shows(*media, bytes.as_deref())
            }
            _ => false,
        }
    }

    fn editor(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EditorState> {
        let (readonly, wrap) = (!self.can_edit(cx), wraps(cx));
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(true)
                .searchable(true)
                .soft_wrap(wrap)
                .default_value(text);
            editor.set_readonly(readonly, cx);
            let marks = Rc::new(Marks(self.marked.clone()));
            editor.create_line_decorations_collection(marks, cx);
            editor
        });
        self.typed = Some(cx.subscribe(&editor, |this, editor, event, cx| {
            if matches!(event, InputEvent::Change) {
                let text = editor.read(cx).value().to_string();
                this.edited(text, cx);
            }
        }));
        editor
    }

    fn lines(&self, lines: Arc<Lines>, cx: &mut Context<Self>) -> Entity<LinesView> {
        let (file, marked) = (cx.entity().downgrade(), self.marked.clone());
        cx.new(|cx| LinesView::new(lines, cx).commented_by(file, marked))
    }

    /// The page of the thread in the web app.
    fn web_page(&self, cx: &App) -> Option<String> {
        let base = Live::get(cx)?.web_base_url()?.trim_end_matches('/');
        let context = self.context.read(cx);
        Some(format!(
            "{base}/{}/{}",
            context.environment_id()?,
            context.thread_id()?
        ))
    }

    /// Scrolls to a line, counted from 1, in the text of the file.
    pub fn reveal(&mut self, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        match &self.body {
            Body::Text(editor) => {
                self.other_mode = false;
                let position = Position {
                    line: line.max(1) - 1,
                    character: 0,
                };
                editor.update(cx, |editor, cx| {
                    editor.set_cursor_position(position, window, cx);
                    editor.focus(window, cx);
                });
            }
            Body::Long(lines) => {
                lines.update(cx, |lines, cx| lines.reveal(line, cx));
                let focus = lines.read(cx).focus_handle();
                window.focus(&focus, cx);
            }
            Body::Table { source, .. } => {
                self.other_mode = true;
                source.update(cx, |source, cx| source.reveal(line, cx));
            }
            _ => self.line = Some(line),
        }
        cx.notify();
    }

    fn edited(&mut self, text: String, cx: &mut Context<Self>) {
        // Showing a newer version of the file is a change too, but nobody made it here.
        if text == self.saved && !self.saves.is_dirty() {
            return;
        }
        self.saves.edited(text);
        // A read that is under way holds the file as it was before this text.
        self.request += 1;
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                this.save = None;
                this.write(cx);
            });
        }));
        cx.notify();
    }

    fn write(&mut self, cx: &mut Context<Self>) {
        if !self.can_edit(cx) || !is_connected(cx) {
            return;
        }
        let Some(place) = self.place.clone() else {
            return;
        };
        let Some(text) = self.saves.start() else {
            return;
        };
        let expected = self.saved_hash.clone();
        let mut payload = write_request(&place.cwd, &place.path, &text);
        if let Some(expected) = expected {
            payload["expectedHash"] = json!(expected);
        }
        live::call_in(
            cx,
            self.environment.clone(),
            "projects.writeFile",
            payload,
            move |this: &mut Self, answer, cx| {
                // The view moved on to another folder, and `leave` took the text with it.
                if this.place.as_ref() != Some(&place) {
                    return;
                }
                if answer
                    .as_ref()
                    .is_err_and(|error| load::read_failure(error) == Some("stale_file"))
                {
                    this.conflict = true;
                    this.saves.ended_conflict(text);
                    this.refresh_conflict_disk(cx);
                    cx.notify();
                    return;
                }
                let written = answer.is_ok();
                if written {
                    this.saved.clone_from(&text);
                    this.saved_hash = Some(hash_text(&text));
                    this.conflict = false;
                }
                this.saves.ended(text, written);
                // After a failure the next edit or a click on the notice tries again.
                if written && this.save.is_none() {
                    this.write(cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn refresh_conflict_disk(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.place.clone() else {
            return;
        };
        live::run(
            cx,
            move |data| async move { Ok(read(data, place).await) },
            move |this, answer, cx| {
                if let Ok(Ok(Content::Text { text, hash })) = answer {
                    this.saved = text;
                    this.saved_hash = hash;
                    this.conflict = true;
                    cx.notify();
                }
            },
        );
    }

    fn keep_mine(&mut self, cx: &mut Context<Self>) {
        self.conflict = false;
        self.saved_hash = None;
        self.write(cx);
    }

    fn text(&self, cx: &App) -> Option<String> {
        Some(match &self.body {
            Body::Text(editor) => editor.read(cx).value().to_string(),
            Body::Long(lines) => lines.read(cx).text().to_owned(),
            Body::Table { source, .. } => source.read(cx).text().to_owned(),
            _ => return None,
        })
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.text(cx) else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FOR).await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_explorer = !self.show_explorer;
        if self.show_explorer && self.explorer.is_none() {
            self.explorer = super::files::part(&self.context, window, cx);
        }
        cx.notify();
    }

    fn is_markdown(&self) -> bool {
        let path = self.path.to_lowercase();
        [".md", ".markdown", ".mdx"]
            .iter()
            .any(|extension| path.ends_with(extension))
    }

    fn render_toolbar(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let mode = match &self.body {
            Body::Text(_) if self.is_markdown() => Some(if self.other_mode {
                (strings::MARKDOWN_SOURCE, AssetIcon::CodeXml)
            } else {
                (strings::RENDER_MARKDOWN, AssetIcon::Eye)
            }),
            Body::Table { .. } => Some(if self.other_mode {
                (strings::SHOW_TABLE, AssetIcon::Table2)
            } else {
                (strings::SHOW_SOURCE, AssetIcon::CodeXml)
            }),
            _ => None,
        };
        let is_text = matches!(
            self.body,
            Body::Text(_) | Body::Long(_) | Body::Table { .. }
        );
        let wrap = wraps(cx);
        toolbar(theme, window)
            .gap_2()
            .child(self.render_place(theme))
            .when_some(mode, |bar, (label, icon)| {
                bar.child(
                    tool_button("file-mode", Icon::new(icon), label, self.other_mode).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.other_mode = !this.other_mode;
                            cx.notify();
                        }),
                    ),
                )
            })
            .when(matches!(self.body, Body::Text(_)), |bar| {
                bar.child(
                    tool_button(
                        "file-wrap",
                        Icon::new(AssetIcon::TextWrap),
                        if wrap {
                            strings::NO_WRAP
                        } else {
                            strings::WRAP
                        },
                        wrap,
                    )
                    .on_click(move |_, _, cx| {
                        // The choice applies at once; only the next start would miss it.
                        let _ = live::save_preferences(cx, &[("wordWrap", json!(!wrap))]);
                    }),
                )
            })
            .when(is_text, |bar| {
                let copied = self.copied.is_some();
                bar.child(
                    tool_button(
                        "file-copy",
                        if copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        },
                        if copied {
                            strings::COPIED
                        } else {
                            strings::COPY
                        },
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                )
            })
            .when(
                matches!(self.body, Body::Long(_) | Body::Table { .. }),
                |bar| {
                    bar.child(
                        tool_button(
                            "file-save",
                            Icon::new(AssetIcon::Download),
                            strings::SAVE,
                            false,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(text) = this.text(cx) {
                                let name = super::shared::file_name(&this.path);
                                document::save_as(name, Arc::new(text.into_bytes()), cx);
                            }
                        })),
                    )
                },
            )
            .when(self.shows_lines(), |bar| {
                bar.child(
                    tool_button(
                        "file-comment",
                        Icon::new(AssetIcon::MessageSquare),
                        diff_strings::COMMENT,
                        self.comment.is_some(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.write_comment(window, cx))),
                )
            })
            .child(
                tool_button(
                    "file-explorer",
                    Icon::new(AssetIcon::FolderTree),
                    if self.show_explorer {
                        strings::HIDE_EXPLORER
                    } else {
                        strings::SHOW_EXPLORER
                    },
                    self.show_explorer,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle_explorer(window, cx))),
            )
            .into_any_element()
    }

    /// The project, the folders and the name (`FileBreadcrumbs.tsx`).
    fn render_place(&self, theme: &Theme) -> Div {
        let muted = theme.colors.muted_foreground;
        let project =
            (!is_absolute(&self.path) && !self.project.is_empty()).then_some(self.project.as_str());
        let path = attachment(&self.path).map_or(self.path.as_str(), |(_, name)| name);
        let parts = path.split(['/', '\\']).filter(|part| !part.is_empty());
        let crumbs: Vec<&str> = project.into_iter().chain(parts).collect();
        let last = crumbs.len().saturating_sub(1);
        div()
            .flex()
            .flex_1()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .text_xs()
            .children(crumbs.into_iter().enumerate().map(|(index, crumb)| {
                let current = index == last;
                div()
                    .flex()
                    .items_center()
                    // The name stays readable; the folders before it give way.
                    .map(|part| {
                        if current {
                            part.flex_none()
                        } else {
                            part.min_w_0()
                        }
                    })
                    .child(
                        div()
                            .max_w(px(160.))
                            .min_w_0()
                            .truncate()
                            .px_0p5()
                            .map(|label| {
                                if current {
                                    label.font_weight(FontWeight::MEDIUM)
                                } else {
                                    label.text_color(muted)
                                }
                            })
                            .child(crumb.to_owned()),
                    )
                    .when(!current, |part| {
                        part.child(
                            Icon::new(IconName::ChevronRight)
                                .size(px(14.))
                                .flex_none()
                                .mx_1()
                                .text_color(muted.opacity(0.6)),
                        )
                    })
            }))
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.body {
            Body::Idle => {
                let reason = if !is_connected(cx) {
                    strings::NOT_CONNECTED
                } else if !may(READ_FILES, cx) {
                    strings::NO_PERMISSION
                } else {
                    strings::NO_PROJECT
                };
                message("file-empty", reason, Theme::installed(cx))
            }
            Body::Loading => loading("file-loading", strings::LOADING),
            Body::Failed(error) => failed(
                "file-failed",
                format!("{error} {}", super::shared::file_name(&self.path)),
                Theme::installed(cx),
                cx.listener(|this, _, _, cx| {
                    this.body = Body::Loading;
                    this.load(cx);
                    cx.notify();
                }),
            ),
            Body::Text(editor) if self.other_mode => {
                let base_dir = self
                    .path
                    .rsplit_once('/')
                    .map(|(folder, _)| folder.to_owned());
                let options = MarkdownOptions {
                    cwd: self.place.as_ref().map(|place| place.cwd.clone()),
                    base_dir,
                    ..MarkdownOptions::default()
                };
                let text = editor.read(cx).value();
                div()
                    .id("file-markdown")
                    .relative()
                    .size_full()
                    .child(
                        div()
                            .id("file-markdown-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.markdown_scroll)
                            .p_4()
                            .text_sm()
                            .child(markdown_view("file-markdown-text", text, options)),
                    )
                    .vertical_scrollbar(&self.markdown_scroll)
                    .into_any_element()
            }
            Body::Text(editor) => div()
                .id("file-editor")
                .size_full()
                .relative()
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    this.point_at(Some(event.position), cx);
                }))
                .on_hover(cx.listener(|this, over: &bool, _, cx| {
                    if !over {
                        this.point_at(None, cx);
                    }
                }))
                .child({
                    let held = Rc::clone(&self.editor_bounds);
                    canvas(move |bounds, _, _| held.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .size_full()
                })
                .child(
                    Editor::new(editor)
                        .h(relative(1.))
                        .appearance(false)
                        .bordered(false)
                        .aria_label(strings::CONTENTS),
                )
                .children(self.gutter_button(cx))
                .into_any_element(),
            Body::Long(lines) => lines.clone().into_any_element(),
            Body::Table { source, .. } if self.other_mode => source.clone().into_any_element(),
            Body::Table { table, .. } => table.clone().into_any_element(),
            Body::Notebook(notebook) => notebook.clone().into_any_element(),
            Body::Image(image) => image.clone().into_any_element(),
            Body::Outside(document) => document.clone().into_any_element(),
        }
    }
}

fn wraps(cx: &App) -> bool {
    preference("wordWrap", true, cx)
}

fn hash_text(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn write_request(cwd: &str, path: &str, text: &str) -> serde_json::Value {
    json!({ "cwd": cwd, "relativePath": path, "contents": text })
}

impl Render for FileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let read_only = matches!(self.body, Body::Text(_)) && !may(WRITE_FILES, cx);
        let explorer = self.explorer.clone().filter(|_| self.show_explorer);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_toolbar(&theme, window, cx))
            .children(self.comment_box(cx))
            .children(self.sent_comments(cx))
            .when(read_only, |view| {
                view.child(notice(strings::READ_ONLY, &theme))
            })
            .when(self.conflict, |view| {
                view.child(
                    div().flex_none().p_2().child(
                        Failed::new("file-save-conflict", strings::CONFLICT)
                            .retry_label(strings::KEEP_MINE)
                            .on_retry(cx.listener(|this, _, _, cx| this.keep_mine(cx))),
                    ),
                )
            })
            .when(!self.conflict && self.saves.failed, |view| {
                view.child(
                    div().flex_none().p_2().child(
                        Failed::new("file-save-failed", strings::SAVE_FAILED)
                            .retry_label(strings::RETRY)
                            .on_retry(cx.listener(|this, _, _, cx| this.write(cx))),
                    ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_body(cx)),
                    )
                    .when_some(explorer, |row, explorer| {
                        row.child(
                            div()
                                .flex_none()
                                .w(px(256.))
                                .h_full()
                                .border_l_1()
                                .border_color(theme.colors.border.opacity(0.6))
                                .child(explorer),
                        )
                    }),
            )
    }
}
