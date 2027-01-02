//! One pull request (`apps/web/src/components/pullRequest/PullRequestDetailPanel.tsx`): what the
//! page holds, how it is read from the server, and its tabs. The folders beside this one add
//! their parts to the same [`PullRequestScreen`].

mod handoff;
mod header;
pub mod model;
pub(in crate::screens) mod parts;
pub mod strings;
pub(super) mod summary;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::component::input::InputState;
use gpui_kit::*;
use ortres_client::pull_request_checks::{
    PullRequestCheck, PullRequestDetailChecks, PullRequestState,
    pull_request_checks_refresh_interval_ms,
};
use ortres_client::pull_request_editing::DescriptionDraft;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::actions::Actions;
use super::code::Code;
use super::comment::Comments;
use super::guide::Guide;
use super::list::parts::Close;
use super::pickers::Pickers;
use super::timeline::model::{Conversation, conversations};
use super::timeline::{Activities, TabList};
use crate::data::DataError;
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;
use crate::shell::Shell;
use crate::theme::Theme;
use crate::ui::{
    Alert, AlertVariant, Button, ButtonSize, ButtonVariant, Empty, Skeleton, ToastData,
    ToastManager, ToastPosition, ToastStack, ToastType,
};
use model::{Activity, ChecksState, Detail, Reference, Target, Term, checks_state, parse_check};
use strings as copy;
pub(in crate::screens) use summary::{label_chip, label_color};

pub const SCREEN_ID: &str = "P1";
pub const IMPLEMENTED: bool = true;

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let theme = shell.theme().clone();
    let target = Target::from_route(shell.route());
    // Another pull request is another page, with its own drafts.
    let key = format!("{SCREEN_ID}:{}", shell.route().search());
    shell.view("main", key, window, cx, |_, cx| {
        PullRequestScreen::live(theme, target, cx)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Summary,
    Guide,
    Timeline,
    Code,
    Checks,
}

/// One read of the server: the last answer stays while the next one is on its way.
pub(in crate::screens) struct Loaded<T> {
    pub value: Option<Arc<T>>,
    pub error: Option<DataError>,
    pub pending: bool,
    turn: u64,
}

impl<T> Default for Loaded<T> {
    fn default() -> Self {
        Self {
            value: None,
            error: None,
            pending: false,
            turn: 0,
        }
    }
}

impl<T> Loaded<T> {
    pub fn known(value: T) -> Self {
        Self {
            value: Some(Arc::new(value)),
            ..Self::default()
        }
    }

    pub fn start(&mut self) -> u64 {
        self.pending = true;
        self.turn += 1;
        self.turn
    }

    /// Whether the answer is the one asked for last; older ones are dropped.
    pub fn finish(&mut self, turn: u64, result: Result<T, DataError>) -> bool {
        if turn != self.turn {
            return false;
        }
        self.pending = false;
        match result {
            Ok(value) => {
                self.value = Some(Arc::new(value));
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }
}

pub(in crate::screens) fn decode<T: DeserializeOwned>(
    method: &'static str,
    value: Value,
) -> Result<T, DataError> {
    serde_json::from_value(value).map_err(|error| DataError::Rpc {
        method: method.to_owned(),
        error: ortres_client::connection::RpcError::Fail(json!({ "message": error.to_string() })),
    })
}

pub struct PullRequestScreen {
    pub(super) theme: Theme,
    pub(super) target: Option<Target>,
    pub(super) reference: Option<Reference>,
    pub(super) connected: bool,
    pub(super) detail: Loaded<Detail>,
    pub(super) activity: Loaded<Activity>,
    pub(super) conversations: Arc<Vec<Conversation>>,
    /// What the poll of the checks last said, over the checks of the detail.
    pub(super) checks: Option<PullRequestDetailChecks>,
    /// The head the reader was shown; a merge or a review applies to it.
    pub(super) shown_head: Option<String>,
    /// `vcs.listRefs`, which names the default branch.
    pub(super) refs: Vec<Value>,
    pub(super) tab: Tab,
    /// What the reader folded or unfolded, away from how it starts.
    pub(super) toggled: HashSet<String>,
    pub(super) title: Option<Entity<InputState>>,
    pub(super) title_subscription: Option<Subscription>,
    pub(super) title_saving: Option<String>,
    pub(super) description: Option<DescriptionDraft>,
    pub(super) invalidating: bool,
    pub(super) copied: Option<(String, Task<()>)>,
    pub(super) actions: Actions,
    /// A checkout for a new thread is being prepared.
    pub(super) handoff: bool,
    /// The thread whose right panel shows the page; it gets what would open a new thread.
    pub(super) beside: Option<WeakEntity<ThreadContext>>,
    /// Closes the page where it is open beside the list.
    pub(super) close: Option<Close>,
    pub(super) comments: Comments,
    pub(super) pickers: Pickers,
    pub(super) activities: Activities,
    pub(super) guide: Guide,
    pub(super) code: Code,
    summary: summary::View,
    pub(super) summary_list: TabList<summary::Row>,
    toasts: ToastManager,
    toast_timer: Option<Task<()>>,
    toast_count: usize,
    /// The time the pictures and the tests are taken at.
    fixed_now: Option<i64>,
    can_write: bool,
    poll: Option<Task<()>>,
    live: Option<Subscription>,
}

impl PullRequestScreen {
    fn empty(theme: Theme, target: Option<Target>) -> Self {
        Self {
            theme,
            target,
            reference: None,
            connected: false,
            detail: Loaded::default(),
            activity: Loaded::default(),
            conversations: Arc::default(),
            checks: None,
            shown_head: None,
            refs: Vec::new(),
            tab: Tab::Summary,
            toggled: HashSet::new(),
            title: None,
            title_subscription: None,
            title_saving: None,
            description: None,
            invalidating: false,
            copied: None,
            actions: Actions::default(),
            handoff: false,
            beside: None,
            close: None,
            comments: Comments::default(),
            pickers: Pickers::default(),
            activities: Activities::default(),
            guide: Guide::default(),
            code: Code::default(),
            summary: summary::View::default(),
            summary_list: TabList::default(),
            toasts: ToastManager::new(),
            toast_timer: None,
            toast_count: 0,
            fixed_now: None,
            can_write: true,
            poll: None,
            live: None,
        }
    }

    /// The page on the server, which it follows.
    pub fn live(theme: Theme, target: Option<Target>, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::empty(theme, target);
        screen.follow(cx);
        screen.live = Some(cx.observe_global::<Live>(|this, cx| this.follow(cx)));
        screen
    }

    /// The page in the right panel of `thread`.
    pub fn beside(mut self, thread: &Entity<ThreadContext>) -> Self {
        self.beside = Some(thread.downgrade());
        self
    }

    /// The page beside the list, with a button that closes it.
    pub fn closes(mut self, close: Close) -> Self {
        self.close = Some(close);
        self
    }

    /// The page on what `fixture.json` recorded, at the time it was recorded.
    pub fn recorded(theme: Theme, tab: Tab) -> Self {
        let recorded = recorded_fixture();
        let mut screen = Self::empty(theme, None);
        screen.connected = true;
        screen.fixed_now = ortres_shared::date_parse::date_parse("2026-03-04T12:00:00Z");
        screen.tab = tab;
        if let Ok(detail) = decode::<Detail>("pullRequests.detail", recorded["detail"].clone()) {
            screen.reference = Some(Reference {
                project_id: detail.project_id.clone(),
                host: None,
                repository: detail.repository.clone(),
                number: detail.number,
            });
            screen.shown_head = detail.head_sha.clone();
            screen.detail = Loaded::known(detail);
        }
        if let Ok(activity) = decode("pullRequests.activity", recorded["activity"].clone()) {
            screen.set_activity(activity);
        }
        screen.refs = recorded["refs"].as_array().cloned().unwrap_or_default();
        screen.guide.enabled = true;
        screen.guide.set_recorded(&recorded["guide"]);
        screen
    }

    /// The recorded page where its comments end, or the same one before anybody wrote.
    pub fn show_recorded_comments(&mut self, without: bool) {
        if without {
            self.conversations = Arc::default();
        }
        self.sync_summary();
        self.summary_list.state.scroll_to_end();
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(live) = Live::get(cx) else {
            return;
        };
        let connected = live
            .connection()
            .is_some_and(|status| status == ortres_client::connection::ConnectionStatus::Connected);
        let config = live.server_config();
        let setting = |pointer: &str| {
            config
                .as_ref()
                .and_then(|config| config.pointer(pointer)?.as_bool())
                == Some(true)
        };
        let guides = setting("/settings/reviewGuidesEnabled");
        self.actions.stacks_supported = setting("/environment/capabilities/threadPullRequests");
        self.actions.checks_supported = setting("/environment/capabilities/pullRequestChecks");
        self.actions.default_method = config
            .as_ref()
            .and_then(|config| config.pointer("/settings/pullRequestMergeMethod")?.as_str())
            .map(str::to_owned);
        let reference = self.reference.clone().or_else(|| {
            let shell = live.shell();
            let projects = shell.iter().filter_map(|shell| shell.snapshot.as_ref());
            self.target
                .as_ref()?
                .resolve(projects.flat_map(|it| it.projects.iter().map(|row| row.value())))
        });
        let mut changed = connected != self.connected || guides != self.guide.enabled;
        let reconnected = connected && !self.connected;
        self.connected = connected;
        self.guide.enabled = guides;
        if self.reference != reference {
            self.reference = reference;
            self.restore_pending(cx);
            changed = true;
        }
        if connected
            && self.reference.is_some()
            && !self.detail.pending
            && (reconnected || (self.detail.value.is_none() && self.detail.error.is_none()))
        {
            self.can_write = allowed("pullRequests.runAction", cx);
            self.guide.can_write = allowed("pullRequests.generateReviewGuide", cx);
            self.load(cx);
        }
        self.sync_code_options(cx);
        if changed {
            cx.notify();
        }
    }

    /// Reads the pull request, its activity, its stack and its guide again.
    pub(super) fn load(&mut self, cx: &mut Context<Self>) {
        self.load_detail(cx);
        self.load_activity(cx);
        if self.guide.enabled {
            self.load_guide(cx);
        }
    }

    fn load_detail(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.with(json!({ "allowStale": false }));
        let turn = self.detail.start();
        live::call(
            cx,
            "pullRequests.detail",
            payload,
            move |this, result, cx| {
                let can_write = this.can_write;
                let result = result
                    .and_then(|value| decode::<Detail>("pullRequests.detail", value))
                    .map(|detail| {
                        if can_write {
                            detail
                        } else {
                            detail.read_only()
                        }
                    });
                if this.detail.finish(turn, result) {
                    this.detail_changed(cx);
                }
            },
        );
        cx.notify();
    }

    fn detail_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(detail) = self
            .detail
            .value
            .clone()
            .filter(|_| self.detail.error.is_none())
        {
            let shown = self.shown_head.clone();
            // The first settled head is the one the reader sees; later ones ask first.
            if self.shown_head.is_none() || !detail.is_open() {
                self.shown_head = detail.head_sha.clone();
            }
            if shown != self.shown_head {
                self.load_code(cx);
            }
            // Newer than what the poll said before it.
            self.checks = None;
            self.title_saving = None;
            self.description = ortres_client::pull_request_editing::description_draft_in_force(
                self.description.as_ref(),
                &detail.url,
                detail.observed_at,
            );
            self.actions.settle(&detail);
            self.load_stack(cx);
            if self.refs.is_empty() {
                self.load_refs(&detail.workspace_root, cx);
            }
            self.start_poll(cx);
        }
        self.changed(cx);
    }

    pub(super) fn load_activity(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.payload();
        let turn = self.activity.start();
        live::call(
            cx,
            "pullRequests.activity",
            payload,
            move |this, result, cx| {
                let result =
                    result.and_then(|value| decode::<Activity>("pullRequests.activity", value));
                if this.activity.finish(turn, result) {
                    if let Some(activity) = &this.activity.value {
                        this.conversations = Arc::new(conversations(activity));
                    }
                    if this.activity.error.is_none() {
                        this.settle_unsure(cx);
                    }
                    this.comments.settle_reactions();
                    this.changed(cx);
                }
            },
        );
    }

    fn set_activity(&mut self, activity: Activity) {
        self.conversations = Arc::new(conversations(&activity));
        self.activity = Loaded::known(activity);
    }

    fn load_refs(&mut self, workspace: &str, cx: &mut Context<Self>) {
        let payload = json!({
            "cwd": workspace,
            "includeMatchingRemoteRefs": true,
            "limit": 2,
        });
        live::call(cx, "vcs.listRefs", payload, |this, result, cx| {
            // Without the default branch the page only lacks the mark of a stacked one.
            if let Some(refs) = result
                .ok()
                .and_then(|value| value.get("refs")?.as_array().cloned())
            {
                this.refs = refs;
                cx.notify();
            }
        });
    }

    /// Asks the host again for the checks while the pull request is open.
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        self.poll = None;
        let open = self.detail.value.as_ref().is_some_and(|it| it.is_open());
        if !self.actions.checks_supported || !open || !self.connected {
            return;
        }
        let wait = pull_request_checks_refresh_interval_ms(self.checks());
        self.poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            let _ = this.update(cx, |this, cx| this.read_checks(cx));
        }));
    }

    fn read_checks(&mut self, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.payload();
        let asked_at = self.detail.turn;
        live::call(
            cx,
            "pullRequests.checks",
            payload,
            move |this, result, cx| {
                if this.detail.turn != asked_at {
                    return;
                }
                match result.map(|value| parse_checks(&value)) {
                    Ok(Some(checks)) if checks.state != PullRequestState::Open => this.load(cx),
                    Ok(Some(checks)) => {
                        this.checks = Some(checks);
                        this.start_poll(cx);
                        this.changed(cx);
                    }
                    // The host does not say, so asking again would not help.
                    Ok(None) => {}
                    Err(_) => this.start_poll(cx),
                }
            },
        );
    }

    /// Has the server forget what it remembers, then reads everything again.
    pub(super) fn refresh_from_host(&mut self, take_new_head: bool, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        if self.invalidating {
            return;
        }
        self.invalidating = true;
        let payload = json!({ "reference": reference.payload() });
        live::call(
            cx,
            "pullRequests.invalidate",
            payload,
            move |this, _, cx| {
                this.invalidating = false;
                if take_new_head {
                    this.shown_head = None;
                } else {
                    this.load_code(cx);
                }
                this.load(cx);
            },
        );
        cx.notify();
    }

    /// Redraws after something changed the height of a row.
    pub(super) fn changed(&mut self, cx: &mut Context<Self>) {
        self.summary_list.state.remeasure();
        self.activities.list.state.remeasure();
        cx.notify();
    }

    pub(super) fn checks(&self) -> &[PullRequestCheck] {
        match (&self.checks, &self.detail.value) {
            (Some(checks), _) => &checks.checks,
            (None, Some(detail)) => &detail.checks,
            (None, None) => &[],
        }
    }

    pub(super) fn checks_state(&self) -> Option<ChecksState> {
        checks_state(self.checks())
    }

    pub(super) fn now(&self) -> i64 {
        self.fixed_now.unwrap_or_else(now_ms)
    }

    pub(super) fn ago(&self, timestamp: &str) -> String {
        model::relative_time(timestamp, self.now())
    }

    pub(super) fn term(&self) -> Term {
        self.detail
            .value
            .as_ref()
            .map_or(Term::PullRequest, |detail| detail.term())
    }

    /// `starts_open`, unless the reader changed it.
    pub(super) fn is_unfolded(&self, key: &str, starts_open: bool) -> bool {
        starts_open != self.toggled.contains(key)
    }

    pub(super) fn toggle_fold(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.toggled.remove(key) {
            self.toggled.insert(key.to_owned());
        }
        self.changed(cx);
    }

    pub(super) fn toast(
        &mut self,
        type_: ToastType,
        title: impl Into<SharedString>,
        description: Option<String>,
        cx: &mut Context<Self>,
    ) -> String {
        self.toast_count += 1;
        let id = format!("pull-request-toast-{}", self.toast_count);
        let mut toast = ToastData::new(id.clone(), title).type_(type_);
        if let Some(description) = description {
            toast = toast.description(description);
        }
        self.toasts.push(toast);
        self.run_toast_timer(cx);
        cx.notify();
        id
    }

    pub(super) fn dismiss_toast(&mut self, id: &str) {
        self.toasts.dismiss(id);
    }

    /// Counts the toasts down, only while there are any.
    fn run_toast_timer(&mut self, cx: &mut Context<Self>) {
        const STEP: Duration = Duration::from_millis(500);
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
                if !matches!(more, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub fn run_command(&mut self, command: &str, cx: &mut Context<Self>) {
        if command == "pullRequest.copyNumber"
            && let Some(reference) = &self.reference
        {
            let number = format!("#{}", reference.number);
            self.copy(number, cx);
        }
    }

    pub(super) fn copy(&mut self, value: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
        let clear = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            });
        });
        self.copied = Some((value, clear));
        cx.notify();
    }

    pub(super) fn is_copied(&self, value: &str) -> bool {
        self.copied
            .as_ref()
            .is_some_and(|(copied, _)| copied == value)
    }

    fn unavailable(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        let (title, description) = if !self.connected {
            (copy::NOT_CONNECTED.to_owned(), None)
        } else {
            match &self.detail.error {
                Some(error) if model::is_not_found(error) => {
                    let number = self.reference.as_ref().map_or(0, |it| it.number);
                    let term = self.term();
                    (
                        copy::NOT_FOUND
                            .replace("{term}", term.title())
                            .replace("{number}", &number.to_string()),
                        Some(copy::NOT_FOUND_HINT.replace("{term}", term.lower())),
                    )
                }
                Some(error) => (
                    copy::COULD_NOT_LOAD.to_owned(),
                    Some(model::readable_failure(error, "")),
                ),
                None => (copy::COULD_NOT_LOAD.to_owned(), None),
            }
        };
        let url = self.target.as_ref().and_then(|target| target.url.clone());
        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .bg(colors.background)
            .child({
                let mut empty = Empty::new("pull-request-unavailable").title(title);
                if let Some(description) = description.filter(|it| !it.is_empty()) {
                    empty = empty.description(description);
                }
                empty
            });
        let mut buttons = div().flex().gap_2();
        if self.connected && self.reference.is_some() {
            buttons = buttons.child(
                Button::new("pull-request-retry")
                    .label(copy::RETRY)
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Outline)
                    .loading(self.detail.pending)
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            );
        }
        if let Some(url) = url {
            buttons = buttons.child(
                Button::new("pull-request-open-on-host")
                    .label(copy::OPEN_ON_HOST)
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        page = page.child(buttons);
        page.into_any_element()
    }

    fn loading(&self) -> AnyElement {
        let bar = |id: &'static str, width: f32, height: f32| {
            Skeleton::new(id).size(px(width), px(height))
        };
        div()
            .id("pull-request-loading")
            .aria_label(copy::LOADING)
            .size_full()
            .flex()
            .flex_col()
            .gap_4()
            .p_4()
            .bg(self.theme.colors.background)
            .child(bar("pull-request-loading-repository", 180., 14.))
            .child(bar("pull-request-loading-title", 420., 22.))
            .child(bar("pull-request-loading-branches", 300., 14.))
            .child(bar("pull-request-loading-tabs", 240., 28.))
            .child(bar("pull-request-loading-text", 560., 120.))
            .into_any_element()
    }

    fn new_commits(&self, detail: &Detail, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.shown_head.as_deref()?;
        if !detail.is_open() || detail.head_sha.as_deref()? == shown {
            return None;
        }
        Some(
            div()
                .px_4()
                .pb_2()
                .child(
                    Alert::new("pull-request-new-commits")
                        .variant(AlertVariant::Warning)
                        .description(copy::NEW_COMMITS.replace("{sha}", model::short_sha(shown)))
                        .action(
                            Button::new("pull-request-load-commits")
                                .label(copy::LOAD_NEW_COMMITS)
                                .size(ButtonSize::Xs)
                                .variant(ButtonVariant::Outline)
                                .disabled(self.invalidating)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.refresh_from_host(true, cx)),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

pub(in crate::screens) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(0))
}

/// Whether the server lets this device call `method`.
pub(in crate::screens) fn allowed(method: &str, cx: &App) -> bool {
    let environment = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.environment(None).ok());
    environment.is_some_and(|it| it.check_permission(method, &json!({})).is_ok())
}

fn parse_checks(value: &Value) -> Option<PullRequestDetailChecks> {
    Some(PullRequestDetailChecks {
        observed_at: value.get("observedAt").and_then(Value::as_f64),
        state: match value.get("state")?.as_str()? {
            "merged" => PullRequestState::Merged,
            "closed" => PullRequestState::Closed,
            _ => PullRequestState::Open,
        },
        checks: value
            .get("checks")?
            .as_array()?
            .iter()
            .filter_map(parse_check)
            .collect(),
    })
}

fn recorded_fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_default()
}

impl Render for PullRequestScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).tracker();
        let Some(detail) = self.detail.value.clone() else {
            let waiting = self.connected && (self.detail.pending || self.reference.is_none());
            let known = self.target.is_some();
            let page = if waiting && known && self.detail.error.is_none() {
                self.loading()
            } else {
                self.unavailable(cx)
            };
            return parts::closable(self.close.as_ref(), page);
        };
        if self.tab == Tab::Guide && !self.guide.enabled {
            self.tab = Tab::Summary;
        }
        self.prepare_writer(&detail, window, cx);
        let body = match self.tab {
            Tab::Summary => self.summary_tab(cx),
            Tab::Guide => self.guide_tab(&detail, window, cx),
            Tab::Timeline => self.timeline_tab(&detail, cx),
            Tab::Code => self.code_tab(&detail, cx),
            Tab::Checks => self.checks_tab(cx),
        };
        let mut toasts = ToastStack::new("pull-request-toasts", ToastPosition::BottomRight);
        for toast in self.toasts.toasts() {
            toasts = toasts.toast(toast.clone());
        }
        let has_toasts = !self.toasts.toasts().is_empty();
        div()
            .id("pull-request")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(
                div()
                    .flex_none()
                    .border_b_1()
                    .border_color(self.theme.colors.border)
                    .child(self.header(&detail, window, cx))
                    .children(self.new_commits(&detail, cx))
                    .children(self.unsent_bar(&detail, cx))
                    .child(self.tab_bar(&detail, cx)),
            )
            .child(div().relative().flex_1().min_h_0().child(body))
            .children(self.composer(&detail, window, cx))
            .children(self.action_dialogs(&detail, cx))
            .children(self.discard_dialog(cx))
            .children(has_toasts.then(|| div().absolute().bottom_4().right_4().child(toasts)))
            .into_any_element()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
pub(super) mod tests;
