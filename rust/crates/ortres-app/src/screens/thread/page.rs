//! The page of one thread or of a new one, put together from the folders beside this file.
//!
//! Each folder has `part`, which gives its view for a [`ThreadContext`] or `None` when it has
//! nothing to show there. Parts never reach into each other: they read the shared
//! [`ThreadContext`] and tell the others through its [`ThreadEvent`]s.

use std::collections::HashSet;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::OpenThread;

use super::announce::Announcer;
use super::draft_id::{self, DraftIds};
use super::find::{self, FindMatch};
use super::panel::details::DetailsView;
use super::{banners, composer, git, panel, queue, requests, terminal, timeline};
use crate::live::Live;
use crate::shell::Shell;
use crate::shell::route::Route;
use crate::theme::Theme;

/// What the title bar's layout buttons and the panels of the page know of each other.
pub struct Layout {
    /// Whether the thread details float over the page.
    pub details: bool,
    /// The threads whose right panel is open.
    pub open_panels: HashSet<String>,
    /// Threads whose panel opens as soon as it is there, whatever was saved for it.
    pub opening_panels: HashSet<String>,
    /// The threads whose terminal drawer is open.
    pub open_drawers: HashSet<String>,
    /// How often the right panel button was pressed, and for which thread.
    pub right_presses: u32,
    pub right_for: String,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            details: true,
            open_panels: HashSet::new(),
            opening_panels: HashSet::new(),
            open_drawers: HashSet::new(),
            right_presses: 0,
            right_for: String::new(),
        }
    }
}

impl Global for Layout {}

impl Layout {
    pub fn details_shown(cx: &App) -> bool {
        cx.try_global::<Self>().is_none_or(|layout| layout.details)
    }

    pub fn panel_open(thread: &str, cx: &App) -> bool {
        let layout = cx.try_global::<Self>();
        layout.is_some_and(|layout| layout.open_panels.contains(thread))
    }

    pub fn drawer_open(thread: &str, cx: &App) -> bool {
        let layout = cx.try_global::<Self>();
        layout.is_some_and(|layout| layout.open_drawers.contains(thread))
    }

    pub fn set_drawer(thread: &str, open: bool, cx: &mut App) {
        let drawers = &mut cx.default_global::<Self>().open_drawers;
        if open {
            drawers.insert(thread.to_owned());
        } else {
            drawers.remove(thread);
        }
    }

    pub fn toggle_details(cx: &mut App) {
        let layout = cx.default_global::<Self>();
        layout.details = !layout.details;
    }

    pub fn press_right_panel(thread: &str, cx: &mut App) {
        let layout = cx.default_global::<Self>();
        layout.right_presses += 1;
        thread.clone_into(&mut layout.right_for);
    }
}

/// What stands above the message box of a new thread, with a little room over it.
const HEADLINE_HEIGHT: f32 = 168.;

/// The card of the details, and the room it takes beside the message lane, as the web has them.
const CARD_WIDTH: f32 = 278.;
const CARD_END: f32 = 13.;
const CARD_ROOM: f32 = CARD_END + CARD_WIDTH + 33.;
/// A narrower chat has no room to show the card.
const CARD_FROM: f32 = 900.;

/// A tab of the right panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelTab {
    Details,
    Changes,
    Files,
    File {
        path: String,
        line: Option<u32>,
    },
    Terminal,
    /// The browser before it has a page.
    Browser,
    /// A page of the thread's browser, by its tab id on the server.
    Page {
        id: String,
    },
    Device,
    Servers,
    Related,
    /// A side chat of the thread, by its id; without one, the entry that starts one.
    SideChat {
        thread: String,
    },
    /// A pull request beside the thread: the query of its page's address, and its `#12`.
    PullRequest {
        query: String,
        label: String,
    },
}

/// A file change of a step, whose diff the right panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDiff {
    pub thread: String,
    pub item: String,
    /// One for as long as the step runs.
    pub revision: String,
}

/// What one part asks of another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadEvent {
    /// For the message box: put this text at the cursor and focus it.
    InsertText(String),
    /// For the message box: take this text out again, when it still holds it.
    RemoveText(String),
    /// For the message box: add this question and these context records to what it holds.
    Hand {
        prompt: String,
        contexts: Vec<serde_json::Value>,
    },
    /// For the message box: a shortcut's command.
    Command(&'static str),
    /// For the right panel: open this tab, or bring it to the front.
    OpenPanel(PanelTab),
    /// For the timeline: scroll to this turn item.
    Reveal(String),
    /// For the timeline: open the search in the thread.
    Find,
    /// For the timeline: show this match of the search, or none any more.
    Match(Option<FindMatch>),
    /// For the timeline: the search in the thread opened or closed.
    Finding(bool),
}

/// What a thread that was not sent yet starts with. The address says it first
/// (`/new?project=&branch=&worktreePath=`), the branch bar changes it, and the message box
/// sends it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NewThread {
    pub project_id: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    /// Whether it gets a worktree of its own; `None` until the server's settings are here.
    pub new_worktree: Option<bool>,
    pub start_from_origin: bool,
    /// The tracked repositories that the worktree takes; `None` leaves it to the server.
    pub repositories: Option<Vec<String>>,
    /// The machine or branch was picked, so load balancing leaves the thread where it is.
    pub machine_chosen: bool,
}

/// The thread that every part of the page shows.
pub struct ThreadContext {
    environment_id: Option<String>,
    thread_id: Option<String>,
    /// The id a new thread already has; `None` for one that was sent.
    draft_id: Option<String>,
    open: Option<OpenThread>,
    new_thread: NewThread,
    /// The last step diff asked for, and how many were: the diff tab may not exist yet.
    diff: Option<(u64, ToolDiff)>,
    _live: Subscription,
    _drafts: Subscription,
}

impl EventEmitter<ThreadEvent> for ThreadContext {}

impl ThreadContext {
    pub fn new(route: &Route, cx: &mut Context<Self>) -> Self {
        let (environment_id, thread_id) = thread_of(route);
        let open = open_timeline(thread_id.as_deref(), cx);
        let live = cx.observe_global::<Live>(|this, cx| {
            // The timeline can be opened only once there is a connection.
            if this.open.is_none() {
                this.open = open_timeline(this.thread_id.as_deref(), cx);
            }
            this.read_draft_id(cx);
            cx.notify();
        });
        let drafts = cx.observe_global::<DraftIds>(|this, cx| {
            this.read_draft_id(cx);
            cx.notify();
        });
        let draft_id = match thread_id {
            Some(_) => None,
            None => draft_id::current(cx),
        };
        Self {
            environment_id,
            draft_id,
            _drafts: drafts,
            thread_id,
            open,
            new_thread: NewThread {
                project_id: route.query("project"),
                branch: route.query("branch"),
                worktree_path: route.query("worktreePath"),
                // A prepared checkout says that no new worktree is wanted.
                new_worktree: route
                    .query("envMode")
                    .filter(|mode| mode == "local")
                    .map(|_| false),
                machine_chosen: route.query("machine").is_some() || route.query("branch").is_some(),
                ..NewThread::default()
            },
            diff: None,
            _live: live,
        }
    }

    pub fn environment_id(&self) -> Option<&str> {
        self.environment_id.as_deref()
    }

    /// `None` for a new thread that was not sent yet.
    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    /// The id that terminals, files and diffs work under: the thread's, or the one a new thread
    /// will be made with.
    pub fn work_id(&self) -> Option<&str> {
        self.thread_id.as_deref().or(self.draft_id.as_deref())
    }

    /// The server's own id of the environment, as a thread's address names it.
    pub fn server_environment_id(&self, cx: &App) -> Option<String> {
        if let Some(id) = &self.environment_id {
            return Some(id.clone());
        }
        let config = Live::get(cx).and_then(Live::server_config)?;
        let id = config.pointer("/environment/environmentId")?.as_str()?;
        Some(id.to_owned())
    }

    fn read_draft_id(&mut self, cx: &mut Context<Self>) {
        if self.thread_id.is_none() {
            self.draft_id = draft_id::current(cx);
        }
    }

    pub fn new_thread(&self) -> &NewThread {
        &self.new_thread
    }

    pub fn set_new_thread(&mut self, new_thread: NewThread, cx: &mut Context<Self>) {
        if self.new_thread != new_thread {
            self.new_thread = new_thread;
            cx.notify();
        }
    }

    pub fn asked_diff(&self) -> Option<&(u64, ToolDiff)> {
        self.diff.as_ref()
    }

    /// Opens the diff tab on one step's change.
    pub fn show_diff(&mut self, diff: ToolDiff, cx: &mut Context<Self>) {
        let asked = self.diff.as_ref().map_or(0, |(asked, _)| *asked);
        self.diff = Some((asked + 1, diff));
        cx.emit(ThreadEvent::OpenPanel(PanelTab::Changes));
        cx.notify();
    }

    /// The timeline, which stays subscribed while the page is open.
    pub fn timeline(&self) -> Option<&OpenThread> {
        self.open.as_ref()
    }
}

fn open_timeline(thread_id: Option<&str>, cx: &App) -> Option<OpenThread> {
    Live::get(cx)?.open_thread(thread_id?)
}

/// `/<environmentId>/<threadId>`; everything else is a new thread.
pub(crate) fn thread_of(route: &Route) -> (Option<String>, Option<String>) {
    let mut segments = route.pathname().split('/').skip(1);
    match (segments.next(), segments.next(), segments.next()) {
        (Some(environment), Some(thread), None)
            if !environment.is_empty() && !thread.is_empty() && environment != "draft" =>
        {
            (Some(environment.to_owned()), Some(thread.to_owned()))
        }
        _ => (None, None),
    }
}

pub struct ThreadPage {
    theme: Theme,
    context: Entity<ThreadContext>,
    git: Option<AnyView>,
    banners: Option<AnyView>,
    timeline: Option<AnyView>,
    find: Option<AnyView>,
    requests: Option<AnyView>,
    queue: Option<AnyView>,
    composer: Option<AnyView>,
    terminal: Option<AnyView>,
    panel: Option<AnyView>,
    card: Entity<DetailsView>,
    announcer: Entity<Announcer>,
    /// The width of the chat column as last laid out.
    chat_width: Pixels,
    _layout: Subscription,
}

impl ThreadPage {
    pub fn new(route: &Route, theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let context = cx.new(|cx| ThreadContext::new(route, cx));
        let names_place = ["project", "branch", "worktreePath"]
            .iter()
            .any(|name| route.query(name).is_some());
        if context.read(cx).thread_id().is_none()
            && !names_place
            && let Some(place) = composer::state::kept_place(window.window_handle(), cx)
        {
            context.update(cx, |context, cx| context.set_new_thread(place, cx));
        }
        Self {
            theme,
            git: git::part(&context, window, cx),
            banners: banners::part(&context, window, cx),
            timeline: timeline::part(&context, window, cx),
            find: find::part(&context, window, cx),
            requests: requests::part(&context, window, cx),
            queue: queue::part(&context, window, cx),
            composer: composer::part(&context, window, cx),
            terminal: terminal::drawer(&context, cx),
            panel: panel::part(&context, window, cx),
            card: cx.new(|cx| DetailsView::new(context.clone(), window, cx).as_card()),
            announcer: cx.new(|cx| Announcer::new(context.clone(), cx)),
            chat_width: px(0.),
            _layout: cx.observe_global::<Layout>(|_, cx| cx.notify()),
            context,
        }
    }

    pub fn context(&self) -> &Entity<ThreadContext> {
        &self.context
    }
}

impl Render for ThreadPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let theme = Theme::installed(cx);
        let sizes = theme.sizes;
        let context = self.context.read(cx);
        let is_new = context.thread_id().is_none();
        let thread = context.work_id().unwrap_or_default().to_owned();
        let width = f32::from(self.chat_width);
        let card = width >= CARD_FROM
            && Layout::details_shown(cx)
            && !Layout::panel_open(&thread, cx)
            && self.card.read(cx).has_project();
        // The lane moves aside only as far as the card would cover it.
        let lane = f32::from(sizes.chat_content_max_width).min(width);
        let overlap = width / 2. + lane / 2. - (width - CARD_ROOM);
        let aside = if card {
            (2. * overlap).clamp(0., CARD_ROOM)
        } else {
            0.
        };
        let entity = cx.entity();
        let measure = canvas(
            move |bounds, _, cx| {
                let width = bounds.size.width;
                if entity.read(cx).chat_width != width {
                    cx.defer(move |cx| {
                        entity.update(cx, |this, cx| {
                            this.chat_width = width;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        );
        let lane = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .pr(px(aside))
            .children(self.banners.clone())
            .when(!is_new, |chat| {
                chat.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .relative()
                        .children(self.timeline.clone())
                        .children(self.find.clone()),
                )
            })
            // A new thread has no messages: its message box stands in the middle of the page,
            // and the headline above it takes no room of its own. An open terminal leaves less
            // room: the box goes down for the headline, and only then does the top give way.
            .when(is_new, |chat| {
                chat.justify_end()
                    .child(div().flex_1().min_h(px(HEADLINE_HEIGHT)))
            })
            .children(self.requests.clone())
            .children(self.queue.clone())
            .children(self.composer.clone())
            .when(is_new, |chat| chat.child(div().flex_1().min_h_0()));
        let chat = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(measure.absolute().inset_0())
            .children(self.git.clone())
            .child(self.announcer.clone())
            .child(lane)
            .children(self.terminal.clone())
            .when(card, |chat| {
                chat.child(
                    div()
                        .absolute()
                        .top(sizes.workspace_topbar_height + px(13.))
                        .right(px(CARD_END))
                        .w(px(CARD_WIDTH))
                        .max_h(relative(0.8))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .rounded(sizes.radius_2xl)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.card)
                        .child(self.card.clone()),
                )
            });
        div()
            .flex()
            .size_full()
            .bg(self.theme.colors.background)
            .child(chat)
            .when_some(self.panel.clone(), |page, panel| page.child(panel))
    }
}

/// What the registry draws for every chat address.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let route = shell.route().clone();
    let theme = shell.theme().clone();
    // Two new threads can differ only in the project or branch of their address.
    let key = format!("thread {}?{}", route.pathname(), route.search());
    shell.view("main", key, window, cx, move |window, cx| {
        ThreadPage::new(&route, theme, window, cx)
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn only_an_environment_and_a_thread_name_a_thread() {
        let thread = |path: &str| thread_of(&Route::parse(path));
        assert_eq!(
            thread("/env-1/thread-1"),
            (Some("env-1".into()), Some("thread-1".into()))
        );
        for new in ["/", "/new", "/draft/draft-1", "/a/b/c"] {
            assert_eq!(thread(new), (None, None), "{new}");
        }
    }
}
