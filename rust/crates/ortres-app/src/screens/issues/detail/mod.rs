//! One issue (`apps/web/src/components/issue/IssueDetailPanel.tsx`): reading it, and what is
//! written back to its tracker.

mod model;
mod picker;
pub mod strings;
#[cfg(test)]
mod tests;
mod view;

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::model::IssueRef;
use crate::live::{self, Live};
use crate::screens::pull_requests::comment::editor::{EditorEvent, EditorStart, MarkdownEditor};
use crate::screens::pull_requests::comment::form::CommentForm;
use crate::screens::pull_requests::comment::reactions::PendingReaction;
use crate::screens::pull_requests::comment::textarea::{
    MarkdownTextarea, TextStart, TextareaChange,
};
use crate::screens::pull_requests::detail::model::readable_failure;
use crate::screens::pull_requests::detail::{Loaded, allowed, decode};
use crate::screens::pull_requests::list::parts::Close;
use crate::screens::pull_requests::timeline::TabList;
use crate::shell::Shell;
use crate::shell::route::Route;
use crate::theme::Theme;
use crate::ui::{ToastData, ToastManager, ToastType};
use model::{Comment, Detail, Item, merge_comments, timeline};
use picker::Picker;
use strings as copy;

pub const SCREEN_ID: &str = "P10";
pub const IMPLEMENTED: bool = true;

const DETAIL: &str = "issues.detail";

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let theme = shell.theme().clone();
    let reference = reference_of(shell.route());
    let key = format!("{SCREEN_ID}:{}", shell.route().search());
    shell.view("main", key, window, cx, |window, cx| {
        IssueScreen::live(theme, reference, window, cx)
    })
}

/// The issue an address names; the web page needs all four parts too.
fn reference_of(route: &Route) -> Option<IssueRef> {
    let find = |key: &str| {
        route
            .query_value(key)
            .map(|value| value.trim_matches('"').to_owned())
            .filter(|value| !value.is_empty())
    };
    Some(IssueRef {
        project_id: find("selectedProjectId")?,
        tracker: find("tracker")?,
        host: find("selectedHost"),
        scope: find("scope")?,
        key: find("key")?,
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Description,
    LinkedPullRequests,
    Older,
    Item(Item),
    /// Where a comment is written.
    Write,
}

struct Editor {
    view: Entity<MarkdownEditor>,
    _events: Subscription,
}

/// The tracker took a change, so a list that shows the issue is out of date.
pub struct Written;

impl EventEmitter<Written> for IssueScreen {}

pub struct IssueScreen {
    theme: Theme,
    reference: Option<IssueRef>,
    connected: bool,
    can_read: bool,
    can_write: bool,
    cwd: String,
    detail: Loaded<Detail>,
    /// Every comment read so far, the older pages included.
    comments: Vec<Comment>,
    cursor: Option<String>,
    loading_older: bool,
    /// What the reader folded or unfolded, away from how it starts.
    toggled: HashSet<String>,
    /// Closes the page where it is open beside the list.
    close: Option<Close>,
    title: Option<(Entity<InputState>, Subscription)>,
    body: Option<Editor>,
    saving: bool,
    changing_state: bool,
    pickers: [Picker; 2],
    candidates: Loaded<Value>,
    reactions: Vec<PendingReaction>,
    composer: Entity<MarkdownTextarea>,
    comment_key: String,
    form: Entity<CommentForm>,
    _composing: [Subscription; 2],
    posting: bool,
    rows: TabList<Row>,
    toasts: ToastManager,
    toast_count: usize,
    toast_timer: Option<Task<()>>,
    fixed_now: Option<i64>,
    live: Option<Subscription>,
}

impl IssueScreen {
    fn empty(
        theme: Theme,
        reference: Option<IssueRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let start = TextStart {
            label: copy::ADD_COMMENT.into(),
            placeholder: copy::LEAVE_COMMENT.into(),
            ..TextStart::default()
        };
        let text_theme = theme.clone();
        let composer =
            cx.new(|cx| MarkdownTextarea::new(text_theme, "issue-comment", start, window, cx));
        let text = composer.clone();
        let form = cx.new(|cx| CommentForm::new("issue-comment-form", text, String::new(), cx));
        let typing = cx.subscribe_in(
            &composer,
            window,
            |this, _, event, window, cx| match event {
                TextareaChange::Submit => this.post_comment(None, window, cx),
                TextareaChange::Edited => {
                    if this.composer.update(cx, |text, cx| text.fit_lines(cx)) {
                        this.rows.show_last();
                    }
                    let text = this.composer.read(cx).value(cx);
                    this.keep_comment(&text, cx);
                    cx.notify();
                }
            },
        );
        let composing = [typing, cx.observe(&form, |this, _, cx| this.changed(cx))];
        let comment_key = match &reference {
            Some(reference) => json!([
                "issue",
                reference.project_id,
                reference.tracker,
                reference.host,
                reference.scope,
                reference.key
            ])
            .to_string(),
            None => String::new(),
        };
        Self {
            theme,
            reference,
            connected: false,
            can_read: true,
            can_write: true,
            cwd: String::new(),
            detail: Loaded::default(),
            comments: Vec::new(),
            cursor: None,
            loading_older: false,
            toggled: HashSet::new(),
            close: None,
            title: None,
            body: None,
            saving: false,
            changing_state: false,
            pickers: Default::default(),
            candidates: Loaded::default(),
            reactions: Vec::new(),
            composer,
            form,
            comment_key,
            _composing: composing,
            posting: false,
            rows: TabList::default(),
            toasts: ToastManager::new(),
            toast_count: 0,
            toast_timer: None,
            fixed_now: None,
            live: None,
        }
    }

    /// The page beside the list, with a button that closes it.
    pub fn closes(mut self, close: Close) -> Self {
        self.close = Some(close);
        self
    }

    /// The issue on the server, which it follows.
    pub fn live(
        theme: Theme,
        reference: Option<IssueRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut screen = Self::empty(theme, reference, window, cx);
        let kept = screen.kept_comment(cx);
        if !kept.is_empty() {
            screen.composer.update(cx, |text, cx| {
                text.set_value(&kept, window, cx);
                text.fit_lines(cx);
            });
        }
        screen.follow(cx);
        screen.live = Some(cx.observe_global::<Live>(|this, cx| this.follow(cx)));
        screen
    }

    fn drafts_file(&self, cx: &App) -> Option<(std::path::PathBuf, &str)> {
        let path = Live::get(cx)?
            .preferences()
            .beside(crate::screens::pull_requests::code::drafts::COMMENTS)?;
        Some((path, self.comment_key.as_str()))
    }

    fn kept_comment(&self, cx: &App) -> String {
        match self.drafts_file(cx) {
            Some((path, key)) => {
                crate::screens::pull_requests::code::drafts::load_summary(&path, key)
            }
            None => String::new(),
        }
    }

    fn keep_comment(&mut self, comment: &str, cx: &mut Context<Self>) {
        let Some((path, key)) = self.drafts_file(cx) else {
            return;
        };
        let _ = crate::screens::pull_requests::code::drafts::store_summary(&path, key, comment);
    }

    /// The issue `fixture.json` recorded, at the time it was recorded.
    pub fn recorded(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::empty(theme, Some(IssueRef::default()), window, cx);
        screen.connected = true;
        screen.fixed_now = ortres_shared::date_parse::date_parse("2026-03-04T12:00:00Z");
        if let Ok(detail) = decode::<Detail>(DETAIL, recorded_fixture()) {
            screen.detail = Loaded::known(detail);
        }
        screen.detail_changed();
        screen
    }

    /// The recorded issue where its comments end.
    pub fn show_recorded_comments(&self) {
        self.rows.state.scroll_to_end();
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(live) = Live::get(cx) else {
            return;
        };
        let connected = live
            .connection()
            .is_some_and(|status| status == ortres_client::connection::ConnectionStatus::Connected);
        if let (Some(reference), Some(shell)) = (&self.reference, live.shell()) {
            let projects = shell.snapshot.iter().flat_map(|it| it.projects.iter());
            let root = projects.map(|row| row.value()).find_map(|project| {
                (project.get("id")?.as_str()? == reference.project_id)
                    .then(|| project.get("workspaceRoot")?.as_str().map(str::to_owned))
                    .flatten()
            });
            self.cwd = root.unwrap_or_default();
        }
        if connected == self.connected {
            return;
        }
        self.connected = connected;
        if connected {
            self.can_read = allowed(DETAIL, cx);
            self.can_write = allowed("issues.comment", cx);
            self.load(cx);
        }
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = self.reference.as_ref().filter(|_| self.can_read) else {
            return;
        };
        let payload = reference.with(json!({}));
        let turn = self.detail.start();
        live::call(cx, DETAIL, payload, move |this, result, cx| {
            let result = result.and_then(|value| decode::<Detail>(DETAIL, value));
            let answered = result.is_ok();
            if !this.detail.finish(turn, result) {
                return;
            }
            if answered {
                this.reactions.retain(|it| it.sending);
                this.detail_changed();
            }
            this.changed(cx);
        });
        cx.notify();
    }

    /// Forgets the older pages too, as the web page's refresh does.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.connected && !self.detail.pending {
            self.comments.clear();
            self.load(cx);
        }
    }

    fn detail_changed(&mut self) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        if self.comments.is_empty() {
            self.cursor = detail.comments_cursor.clone();
        }
        merge_comments(&mut self.comments, detail.comments.clone());
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let Some(detail) = &self.detail.value else {
            return;
        };
        let mut rows = vec![Row::Description];
        if !detail.linked_pull_requests.is_empty() {
            rows.push(Row::LinkedPullRequests);
        }
        if self.cursor.is_some() {
            rows.push(Row::Older);
        }
        let items = timeline(&self.comments, &detail.events);
        rows.extend(items.into_iter().map(Row::Item));
        if detail.capabilities.comment {
            rows.push(Row::Write);
        }
        self.rows.sync(rows);
    }

    /// Redraws after something changed the height of a row.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.rows.state.remeasure();
        cx.notify();
    }

    /// `starts_open`, unless the reader changed it.
    fn is_unfolded(&self, key: &str, starts_open: bool) -> bool {
        starts_open != self.toggled.contains(key)
    }

    fn toggle_fold(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.toggled.remove(key) {
            self.toggled.insert(key.to_owned());
        }
        self.changed(cx);
    }

    fn load_older(&mut self, cx: &mut Context<Self>) {
        let (Some(reference), Some(cursor)) = (&self.reference, &self.cursor) else {
            return;
        };
        if self.loading_older || self.detail.pending {
            return;
        }
        let asked = cursor.clone();
        let payload = reference.with(json!({ "cursor": cursor }));
        self.loading_older = true;
        live::call(cx, "issues.comments", payload, move |this, result, cx| {
            this.loading_older = false;
            match result {
                // A refresh meanwhile starts over from its own cursor.
                Ok(_) if this.cursor.as_ref() != Some(&asked) => {}
                Ok(page) => {
                    let comments = decode("issues.comments", page["comments"].clone());
                    merge_comments(&mut this.comments, comments.unwrap_or_default());
                    this.cursor = page["nextCursor"].as_str().map(str::to_owned);
                }
                Err(_) => {
                    this.toast(ToastType::Error, copy::OLDER_COMMENTS_FAILED, None, cx);
                }
            }
            this.rebuild();
            this.changed(cx);
        });
        cx.notify();
    }

    /// One write; a refused one says why, and `done` hears how it went.
    fn write(
        &mut self,
        method: &'static str,
        extra: Value,
        refused: &'static str,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
    ) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.with(extra);
        live::call(cx, method, payload, move |this, result, cx| {
            if let Err(error) = &result {
                let reason = readable_failure(error, copy::TRACKER_REFUSED);
                this.toast(ToastType::Error, refused, Some(reason), cx);
            }
            done(this, result.is_ok(), cx);
            if result.is_ok() {
                this.load(cx);
                cx.emit(Written);
            }
            this.changed(cx);
        });
        self.changed(cx);
    }

    fn move_to(&mut self, state: String, cx: &mut Context<Self>) {
        if self.changing_state {
            return;
        }
        self.changing_state = true;
        self.write(
            "issues.setState",
            json!({ "state": state }),
            copy::STATE_NOT_CHANGED,
            cx,
            |this, _, _| this.changing_state = false,
        );
    }

    fn save(&mut self, patch: Value, close_title: bool, cx: &mut Context<Self>) {
        self.saving = true;
        if let Some(editor) = &self.body {
            editor.view.update(cx, |it, cx| it.set_saving(true, cx));
        }
        self.write(
            "issues.update",
            patch,
            copy::ISSUE_NOT_UPDATED,
            cx,
            move |this, saved, cx| {
                this.saving = false;
                if saved {
                    if close_title {
                        this.title = None;
                        if let Some(editor) = &this.body {
                            editor.view.update(cx, |it, cx| it.set_saving(false, cx));
                        }
                    } else {
                        this.body = None;
                    }
                } else if let Some(editor) = &this.body {
                    editor.view.update(cx, |it, cx| it.set_saving(false, cx));
                }
            },
        );
    }

    fn edit_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail.value else {
            return;
        };
        let title = detail.title.clone();
        let state = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let typing = cx.subscribe(&state, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_title(cx);
            }
        });
        state.update(cx, |state, cx| state.focus(window, cx));
        self.title = Some((state, typing));
        self.changed(cx);
    }

    fn save_title(&mut self, cx: &mut Context<Self>) {
        let (Some((state, _)), Some(detail)) = (&self.title, &self.detail.value) else {
            return;
        };
        if self.saving {
            return;
        }
        let title = state.read(cx).value().trim().to_owned();
        if title.is_empty() || title == detail.title {
            self.title = None;
            self.changed(cx);
        } else {
            self.save(json!({ "title": title }), true, cx);
        }
    }

    fn edit_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail.value else {
            return;
        };
        let start = EditorStart {
            text: TextStart {
                label: copy::DESCRIPTION.into(),
                value: detail.body.clone(),
                ..TextStart::default()
            },
            cwd: self.cwd.clone(),
            allow_empty: true,
        };
        let theme = self.theme.clone();
        let view = cx.new(|cx| MarkdownEditor::new(theme, "issue-body", start, window, cx));
        let events = cx.subscribe(&view, |this, _, event, cx| match event {
            EditorEvent::Save(body) => this.save(json!({ "body": body }), false, cx),
            EditorEvent::Cancel => {
                this.body = None;
                this.changed(cx);
            }
        });
        self.body = Some(Editor {
            view,
            _events: events,
        });
        self.changed(cx);
    }

    /// Posts what is written, and then moves the issue to `then`.
    fn post_comment(&mut self, then: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail.value else {
            return;
        };
        let body = self.composer.read(cx).value(cx);
        if self.posting || body.trim().is_empty() || !detail.access(self.can_write).comment {
            return;
        }
        self.posting = true;
        // What is typed now would be emptied with what was sent.
        self.composer
            .update(cx, |text, cx| text.set_disabled(true, cx));
        let handle = window.window_handle();
        self.write(
            "issues.comment",
            json!({ "body": body }),
            copy::COMMENT_NOT_POSTED,
            cx,
            move |this, posted, cx| {
                this.posting = false;
                this.composer
                    .update(cx, |text, cx| text.set_disabled(false, cx));
                if !posted {
                    return;
                }
                this.keep_comment("", cx);
                if let Some(state) = then {
                    this.move_to(state, cx);
                }
                let (composer, form) = (this.composer.clone(), this.form.clone());
                // Clearing the field needs the window, which is free once this update is over.
                cx.spawn(async move |this, cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        composer.update(cx, |text, cx| {
                            text.set_value("", window, cx);
                            text.fit_lines(cx);
                        });
                        form.update(cx, |form, cx| form.write(cx));
                    });
                    let _ = this.update(cx, |this, cx| this.changed(cx));
                })
                .detach();
            },
        );
    }

    fn react(
        &mut self,
        subject: String,
        content: &'static str,
        reacted: bool,
        cx: &mut Context<Self>,
    ) {
        let mut extra = json!({ "content": content, "reacted": reacted });
        // The description is the issue itself.
        if !subject.is_empty() {
            extra["subjectId"] = json!(subject);
        }
        let change = PendingReaction {
            subject,
            content: content.to_owned(),
            reacted,
            sending: true,
        };
        self.reactions
            .retain(|it| it.subject != change.subject || it.content != change.content);
        self.reactions.push(change.clone());
        self.write(
            "issues.react",
            extra,
            copy::REACTION_NOT_SAVED,
            cx,
            move |this, saved, _| {
                let Some(index) = this.reactions.iter().position(|it| *it == change) else {
                    return;
                };
                if saved {
                    this.reactions[index].sending = false;
                } else {
                    this.reactions.remove(index);
                }
            },
        );
    }

    fn toast(
        &mut self,
        type_: ToastType,
        title: &'static str,
        description: Option<String>,
        cx: &mut Context<Self>,
    ) {
        const STEP: Duration = Duration::from_millis(500);
        self.toast_count += 1;
        let mut toast =
            ToastData::new(format!("issue-toast-{}", self.toast_count), title).type_(type_);
        if let Some(description) = description {
            toast = toast.description(description);
        }
        self.toasts.push(toast);
        // Runs only while there are any.
        self.toast_timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(STEP).await;
                let more = this.update(cx, |this, cx| {
                    let before = this.toasts.toasts().len();
                    this.toasts.tick(STEP);
                    let after = this.toasts.toasts().len();
                    if before != after {
                        cx.notify();
                    }
                    after > 0
                });
                if !more.unwrap_or(false) {
                    break;
                }
            }
        }));
        cx.notify();
    }
}

fn recorded_fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null)
}
