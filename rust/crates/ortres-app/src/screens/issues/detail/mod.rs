//! Issue detail: one issue with its text, comments, labels, assignees and linked threads.
//! Rules ported from `pullRequestDetail.logic.ts` and `pullRequestList.logic.ts`.
//! Rendering will use `crate::theme` and `crate::ui` once the native app base lands.

pub mod strings;

use serde::{Deserialize, Serialize};

const VISIBLE_COMMENTS: usize = 50;
const VISIBLE_THREADS: usize = 20;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Person {
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LinkedPullRequest {
    pub number: u64,
    pub title: String,
    pub state: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub key: String,
    pub display_key: String,
    pub url: String,
    #[serde(default)]
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub state: String,
    #[serde(default)]
    pub state_reason: Option<String>,
    #[serde(default)]
    pub author: Option<Person>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub assignees: Vec<Person>,
    #[serde(default)]
    pub comment_count: usize,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub linked_pull_requests: Vec<LinkedPullRequest>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    #[serde(default)]
    pub author: Option<Person>,
    pub body: String,
    pub created_at: String,
    #[serde(default)]
    pub edited_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct LinkedThread {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct CurrentThread {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub linked_here: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    #[serde(default)]
    pub labels_blocked: Option<String>,
    #[serde(default)]
    pub assignees_blocked: Option<String>,
    #[serde(default)]
    pub comment_blocked: Option<String>,
    #[serde(default)]
    pub read_only_reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub can_read: bool,
    #[serde(default)]
    pub can_operate: bool,
    #[serde(default)]
    pub can_comment: bool,
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub provider: String,
    pub environment_id: String,
    #[serde(default)]
    pub issue: Option<Issue>,
    #[serde(default)]
    pub tracker_labels: Vec<Label>,
    #[serde(default)]
    pub tracker_people: Vec<Person>,
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default)]
    pub comments_next_cursor: Option<String>,
    #[serde(default)]
    pub linked_threads: Vec<LinkedThread>,
    #[serde(default)]
    pub current_thread: Option<CurrentThread>,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub failed: bool,
    #[serde(default)]
    pub loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewState {
    Loading,
    Ready,
    Empty,
    Failed(String),
    Disconnected,
    NoPermission,
    NotFound,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PickerState {
    pub open: bool,
    pub query: String,
    pub pending: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    State,
    Title,
    Description,
    Labels,
    Assignees,
    Comment,
    Link,
    Unlink,
    Refresh,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Error { title: String, description: String },
}

pub trait Callbacks {
    fn change_state(&mut self, state: String);
    fn save_title(&mut self, title: String);
    fn save_description(&mut self, body: String);
    fn set_labels(&mut self, labels: Vec<String>);
    fn set_assignees(&mut self, logins: Vec<String>);
    fn post_comment(&mut self, body: String);
    fn load_older_comments(&mut self, cursor: String);
    fn refresh(&mut self);
    fn open_on_provider(&mut self, url: String);
    fn open_linked_thread(&mut self, thread: String);
    fn link_thread(&mut self, thread: String);
    fn unlink_thread(&mut self, thread: String);
    fn open_pull_request(&mut self, url: String);
    fn open_palette(&mut self, query: String);
    fn start_thread(&mut self);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub notice: Option<Notice>,
    pub editing_title: Option<String>,
    pub editing_body: Option<String>,
    pub editing_labels: bool,
    pub editing_assignees: bool,
    pub label_query: String,
    pub people_query: String,
    pub link_picker: PickerState,
    pub comment_draft: String,
    pub posting_comment: bool,
    pub loading_older: bool,
    pub visible_comments: usize,
    pub visible_threads: usize,
    pub linked_threads_known: bool,
    pub last_linked_threads: Vec<LinkedThread>,
    pub pending_change: Option<Change>,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        let last_linked_threads = fixture.linked_threads.clone();
        Self {
            fixture,
            notice: None,
            editing_title: None,
            editing_body: None,
            editing_labels: false,
            editing_assignees: false,
            label_query: String::new(),
            people_query: String::new(),
            link_picker: PickerState::default(),
            comment_draft: String::new(),
            posting_comment: false,
            loading_older: false,
            visible_comments: VISIBLE_COMMENTS,
            visible_threads: VISIBLE_THREADS,
            linked_threads_known: true,
            last_linked_threads,
            pending_change: None,
        }
    }

    pub fn view_state(&self) -> ViewState {
        if self.fixture.connection == "disconnected"
            || self.fixture.connection == "offline" && self.fixture.issue.is_none()
        {
            return ViewState::Disconnected;
        }
        if !self.fixture.can_read {
            return ViewState::NoPermission;
        }
        if self.fixture.connection == "loading" || self.fixture.loading {
            return ViewState::Loading;
        }
        if self.fixture.connection == "failed" || self.fixture.failed {
            return ViewState::Failed(
                self.fixture
                    .error
                    .clone()
                    .unwrap_or_else(|| strings::COULD_NOT_LOAD.to_owned()),
            );
        }
        if self.fixture.connection == "not-found" {
            return ViewState::NotFound;
        }
        if self.fixture.issue.is_none() {
            return ViewState::Empty;
        }
        ViewState::Ready
    }

    pub fn issue(&self) -> Option<&Issue> {
        self.fixture.issue.as_ref()
    }

    pub fn state_label(&self) -> &'static str {
        match self.issue().map(|i| i.state.as_str()) {
            Some("closed") => strings::CLOSED,
            _ => strings::OPEN,
        }
    }

    pub fn state_aria(&self) -> String {
        strings::ISSUE_STATE.replace("{state}", self.state_label())
    }

    pub fn open_on_provider_aria(&self) -> String {
        strings::OPEN_ISSUE_ON
            .replace(
                "{issue}",
                self.issue().map(|i| i.display_key.as_str()).unwrap_or(""),
            )
            .replace("{provider}", &self.fixture.provider)
    }

    pub fn can_edit(&self) -> bool {
        self.fixture.can_edit && self.fixture.permissions.read_only_reason.is_none()
    }

    pub fn can_operate(&self) -> bool {
        self.fixture.can_operate
    }

    pub fn can_comment(&self) -> bool {
        self.fixture.can_comment
            && self.fixture.can_operate
            && self.fixture.permissions.comment_blocked.is_none()
    }

    pub fn comment_blocked_reason(&self) -> Option<String> {
        if self.can_comment() {
            return None;
        }
        self.fixture
            .permissions
            .comment_blocked
            .clone()
            .or_else(|| Some(strings::CANNOT_COMMENT.to_owned()))
    }

    pub fn labels_blocked_reason(&self) -> Option<String> {
        if !self.can_operate() {
            return Some(strings::LABELS_TRIAGE.to_owned());
        }
        self.fixture.permissions.labels_blocked.clone()
    }

    pub fn assignees_blocked_reason(&self) -> Option<String> {
        if !self.can_operate() {
            return Some(strings::ASSIGNEES_TRIAGE.to_owned());
        }
        self.fixture.permissions.assignees_blocked.clone()
    }

    pub fn description_text(&self) -> String {
        let body = self.issue().map(|i| i.body.as_str()).unwrap_or("");
        match visible_body(body) {
            Some(text) => text.to_owned(),
            None => strings::NO_DESCRIPTION.to_owned(),
        }
    }

    pub fn ordered_comments(&self) -> Vec<&Comment> {
        let mut comments: Vec<&Comment> = self.fixture.comments.iter().collect();
        comments.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        comments
    }

    pub fn visible_comments(&self) -> Vec<Comment> {
        self.ordered_comments()
            .into_iter()
            .take(self.visible_comments)
            .cloned()
            .collect()
    }

    pub fn has_older_comments(&self) -> bool {
        self.fixture.comments_next_cursor.is_some()
            || self.fixture.comments.len() > self.visible_comments
    }

    pub fn activity_title(&self) -> String {
        match self.issue().map(|i| i.comment_count).unwrap_or(0) {
            0 => strings::ACTIVITY.to_owned(),
            count => strings::ACTIVITY_COUNT.replace("{count}", &count.to_string()),
        }
    }

    pub fn merge_comments(&mut self, older: Vec<Comment>) {
        self.fixture.comments = merge_comments(&self.fixture.comments, older);
        self.loading_older = false;
    }

    pub fn finish_older_load(
        &mut self,
        comments: Option<Vec<Comment>>,
        cursor: Option<String>,
        ok: bool,
    ) {
        self.loading_older = false;
        if !ok {
            self.notice = Some(Notice::Error {
                title: strings::OLDER_COMMENTS_FAILED.to_owned(),
                description: strings::TRACKER_REFUSED.to_owned(),
            });
            return;
        }
        if let Some(older) = comments {
            self.merge_comments(older);
        }
        self.fixture.comments_next_cursor = cursor;
    }

    pub fn request_older(&mut self, callbacks: &mut dyn Callbacks) {
        if self.loading_older {
            return;
        }
        if let Some(cursor) = self.fixture.comments_next_cursor.clone() {
            self.loading_older = true;
            callbacks.load_older_comments(cursor);
        } else if self.fixture.comments.len() > self.visible_comments {
            self.visible_comments += VISIBLE_COMMENTS;
        }
    }

    pub fn start_edit_title(&mut self) {
        if self.can_edit() && self.editing_title.is_none() {
            self.editing_title = Some(self.issue().map(|i| i.title.clone()).unwrap_or_default());
        }
    }

    pub fn edit_title_draft(&mut self, value: String) {
        if self.editing_title.is_some() {
            self.editing_title = Some(value);
        }
    }

    pub fn cancel_title(&mut self) {
        self.editing_title = None;
    }

    pub fn save_title(&mut self, callbacks: &mut dyn Callbacks) {
        let Some(draft) = self.editing_title.clone() else {
            return;
        };
        let trimmed = draft.trim().to_owned();
        if trimmed.is_empty() || Some(&trimmed) == self.issue().map(|i| &i.title).as_ref() {
            self.editing_title = None;
            return;
        }
        self.pending_change = Some(Change::Title);
        callbacks.save_title(trimmed);
    }

    pub fn finish_title(&mut self, ok: bool, failure: Option<String>) {
        self.pending_change = None;
        if ok {
            if let (Some(issue), Some(draft)) =
                (self.fixture.issue.as_mut(), self.editing_title.take())
            {
                issue.title = draft.trim().to_owned();
            }
        } else {
            self.notice = Some(Notice::Error {
                title: strings::ISSUE_NOT_UPDATED.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
        }
    }

    pub fn start_edit_body(&mut self) {
        if self.can_edit() && self.editing_body.is_none() {
            self.editing_body = Some(self.issue().map(|i| i.body.clone()).unwrap_or_default());
        }
    }

    pub fn edit_body_draft(&mut self, value: String) {
        if self.editing_body.is_some() {
            self.editing_body = Some(value);
        }
    }

    pub fn cancel_body(&mut self) {
        self.editing_body = None;
    }

    pub fn save_body(&mut self, callbacks: &mut dyn Callbacks) {
        let Some(draft) = self.editing_body.clone() else {
            return;
        };
        if Some(&draft) == self.issue().map(|i| &i.body).as_ref() {
            self.editing_body = None;
            return;
        }
        self.pending_change = Some(Change::Description);
        callbacks.save_description(draft);
    }

    pub fn finish_body(&mut self, ok: bool, failure: Option<String>) {
        self.pending_change = None;
        if ok {
            if let (Some(issue), Some(draft)) =
                (self.fixture.issue.as_mut(), self.editing_body.take())
            {
                issue.body = draft;
            }
        } else {
            self.notice = Some(Notice::Error {
                title: strings::ISSUE_NOT_UPDATED.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
        }
    }

    pub fn toggle_state(&mut self, callbacks: &mut dyn Callbacks) {
        if !self.fixture.can_operate {
            return;
        }
        let Some(issue) = &self.fixture.issue else {
            return;
        };
        let next = if issue.state == "closed" {
            "open"
        } else {
            "closed"
        };
        self.pending_change = Some(Change::State);
        callbacks.change_state(next.to_owned());
    }

    pub fn finish_state(&mut self, ok: bool, failure: Option<String>) {
        self.pending_change = None;
        if !ok {
            self.notice = Some(Notice::Error {
                title: strings::STATE_NOT_CHANGED.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
        }
    }

    pub fn set_state(&mut self, state: &str) {
        if let Some(issue) = self.fixture.issue.as_mut() {
            issue.state = state.to_owned();
            issue.state_reason = if state == "closed" {
                Some("completed".into())
            } else {
                None
            };
        }
    }

    pub fn label_choices(&self) -> Vec<Label> {
        let applied: Vec<String> = self
            .issue()
            .map(|i| i.labels.iter().map(|l| l.name.to_lowercase()).collect())
            .unwrap_or_default();
        let needle = self.label_query.trim().to_lowercase();
        self.fixture
            .tracker_labels
            .iter()
            .map(|label| Label {
                name: label.name.clone(),
                color: pull_request_label_color(label.color.as_deref()),
            })
            .filter(|label| {
                needle.is_empty()
                    || label.name.to_lowercase().contains(&needle)
                    || applied.contains(&label.name.to_lowercase())
            })
            .collect()
    }

    pub fn people_choices(&self) -> Vec<Person> {
        let needle = self.people_query.trim().to_lowercase();
        self.fixture
            .tracker_people
            .iter()
            .filter(|p| {
                needle.is_empty()
                    || p.login.to_lowercase().contains(&needle)
                    || p.name
                        .as_ref()
                        .is_some_and(|n| n.to_lowercase().contains(&needle))
            })
            .cloned()
            .collect()
    }

    pub fn toggle_label(&mut self, name: &str, callbacks: &mut dyn Callbacks) {
        if self.labels_blocked_reason().is_some() {
            return;
        }
        let Some(issue) = &self.fixture.issue else {
            return;
        };
        let mut names: Vec<String> = issue.labels.iter().map(|l| l.name.clone()).collect();
        if let Some(pos) = names.iter().position(|n| n == name) {
            names.remove(pos);
        } else {
            names.push(name.to_owned());
        }
        self.pending_change = Some(Change::Labels);
        callbacks.set_labels(names);
    }

    pub fn finish_labels(
        &mut self,
        labels: Option<Vec<String>>,
        ok: bool,
        failure: Option<String>,
    ) {
        self.pending_change = None;
        if !ok {
            self.notice = Some(Notice::Error {
                title: strings::COULD_NOT_CHANGE_LABELS.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
            return;
        }
        if let (Some(issue), Some(names)) = (self.fixture.issue.as_mut(), labels) {
            issue.labels = names
                .into_iter()
                .map(|name| {
                    let known = self.fixture.tracker_labels.iter().find(|l| l.name == name);
                    Label {
                        name,
                        color: known.and_then(|l| pull_request_label_color(l.color.as_deref())),
                    }
                })
                .collect();
        }
    }

    pub fn toggle_assignee(&mut self, login: &str, callbacks: &mut dyn Callbacks) {
        if self.assignees_blocked_reason().is_some() {
            return;
        }
        let Some(issue) = &self.fixture.issue else {
            return;
        };
        let mut logins: Vec<String> = issue.assignees.iter().map(|p| p.login.clone()).collect();
        if let Some(pos) = logins.iter().position(|n| n == login) {
            logins.remove(pos);
        } else {
            logins.push(login.to_owned());
        }
        self.pending_change = Some(Change::Assignees);
        callbacks.set_assignees(logins);
    }

    pub fn finish_assignees(
        &mut self,
        people: Option<Vec<Person>>,
        ok: bool,
        failure: Option<String>,
    ) {
        self.pending_change = None;
        if !ok {
            self.notice = Some(Notice::Error {
                title: strings::COULD_NOT_CHANGE_ASSIGNEES.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
            return;
        }
        if let (Some(issue), Some(people)) = (self.fixture.issue.as_mut(), people) {
            issue.assignees = people;
        }
    }

    pub fn post_comment(&mut self, callbacks: &mut dyn Callbacks) {
        let body = self.comment_draft.trim().to_owned();
        if body.is_empty() || self.posting_comment || !self.can_comment() {
            return;
        }
        self.posting_comment = true;
        self.pending_change = Some(Change::Comment);
        callbacks.post_comment(body);
    }

    pub fn finish_comment(&mut self, comment: Option<Comment>, ok: bool, failure: Option<String>) {
        self.posting_comment = false;
        self.pending_change = None;
        if !ok {
            self.notice = Some(Notice::Error {
                title: strings::COMMENT_FAILED.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
            return;
        }
        if let Some(comment) = comment {
            self.fixture.comments.push(comment);
            if let Some(issue) = &mut self.fixture.issue {
                issue.comment_count += 1;
            }
            self.comment_draft.clear();
        }
    }

    pub fn linked_threads(&self) -> Vec<LinkedThread> {
        let source = if self.linked_threads_known {
            &self.fixture.linked_threads
        } else {
            &self.last_linked_threads
        };
        source
            .iter()
            .filter(|t| !t.hidden && !t.archived)
            .take(self.visible_threads)
            .cloned()
            .collect()
    }

    pub fn linked_threads_label(&self) -> String {
        let count = self.linked_threads().len();
        if count == 0 {
            strings::LINKED_THREADS.to_owned()
        } else if count == 1 {
            strings::LINKED_FROM_ONE.replace("{count}", "1")
        } else {
            strings::LINKED_FROM_MANY.replace("{count}", &count.to_string())
        }
    }

    pub fn linked_threads_hint(&self) -> String {
        strings::LINKED_SEARCH_HINT.replace("{label}", &self.linked_threads_label())
    }

    pub fn linked_here(&self) -> bool {
        self.fixture
            .current_thread
            .as_ref()
            .is_some_and(|t| t.linked_here)
    }

    pub fn link_action_label(&self) -> &'static str {
        if self.linked_here() {
            strings::UNLINK_FROM_THIS
        } else if self.fixture.current_thread.is_some() {
            strings::LINK_TO_THIS
        } else {
            strings::LINK_TO_THREAD
        }
    }

    pub fn link_action_aria(&self) -> &'static str {
        if self.linked_here() {
            strings::UNLINK_FROM_THREAD
        } else {
            strings::LINK_TO_THREAD
        }
    }

    pub fn link_action(&mut self, callbacks: &mut dyn Callbacks) {
        if !self.can_operate() || self.link_picker.pending {
            return;
        }
        match &self.fixture.current_thread {
            Some(thread) => {
                let id = thread.id.clone();
                if self.linked_here() {
                    self.link_picker.pending = true;
                    self.pending_change = Some(Change::Unlink);
                    callbacks.unlink_thread(id);
                } else {
                    self.link_picker.pending = true;
                    self.pending_change = Some(Change::Link);
                    callbacks.link_thread(id);
                }
            }
            None => self.link_picker.open = true,
        }
    }

    pub fn pick_thread(&mut self, thread: String, callbacks: &mut dyn Callbacks) {
        if self.link_picker.pending {
            return;
        }
        self.link_picker.pending = true;
        self.pending_change = Some(Change::Link);
        callbacks.link_thread(thread);
    }

    pub fn finish_link(&mut self, remove: bool, ok: bool, failure: Option<String>) {
        self.link_picker.pending = false;
        self.pending_change = None;
        if !ok {
            self.notice = Some(Notice::Error {
                title: if remove {
                    strings::COULD_NOT_UNLINK
                } else {
                    strings::COULD_NOT_LINK
                }
                .to_owned(),
                description: failure.unwrap_or_else(|| strings::SERVER_REFUSED.to_owned()),
            });
            return;
        }
        self.link_picker.open = false;
        if let Some(thread) = &mut self.fixture.current_thread {
            thread.linked_here = !remove;
        }
    }

    pub fn open_linked_threads_in_palette(&mut self, callbacks: &mut dyn Callbacks) {
        let query = self.issue().map(|i| i.url.clone()).unwrap_or_default();
        callbacks.open_palette(query);
    }

    pub fn refresh(&mut self, callbacks: &mut dyn Callbacks) {
        self.pending_change = Some(Change::Refresh);
        self.notice = None;
        callbacks.refresh();
    }

    pub fn finish_refresh(&mut self, ok: bool, failure: Option<String>) {
        self.pending_change = None;
        if !ok {
            self.notice = Some(Notice::Error {
                title: strings::COULD_NOT_REFRESH.to_owned(),
                description: failure.unwrap_or_else(|| strings::TRACKER_REFUSED.to_owned()),
            });
        }
    }

    pub fn linked_pull_requests(&self) -> Vec<LinkedPullRequest> {
        self.issue()
            .map(|i| i.linked_pull_requests.clone())
            .unwrap_or_default()
    }
}

pub fn visible_body(body: &str) -> Option<&str> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub fn pull_request_label_color(color: Option<&str>) -> Option<String> {
    let hex = color?.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{}", hex.to_lowercase()))
    } else {
        None
    }
}

pub fn merge_comments(base: &[Comment], loaded: &[Comment]) -> Vec<Comment> {
    let mut seen: Vec<String> = base.iter().map(|c| c.id.clone()).collect();
    let mut merged = base.to_vec();
    for comment in loaded {
        if !seen.contains(&comment.id) {
            seen.push(comment.id.clone());
            merged.push(comment.clone());
        }
    }
    merged
}

pub fn readable_failure(failure: Option<&str>, hint: &str) -> String {
    failure
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or(hint)
        .to_owned()
}

pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid issue detail fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "P10";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
mod tests;
