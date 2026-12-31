//! The page of one thread or of a new one, put together from the folders beside this file.
//!
//! Each folder has `part`, which gives its view for a [`ThreadContext`] or `None` when it has
//! nothing to show there. Parts never reach into each other: they read the shared
//! [`ThreadContext`] and tell the others through its [`ThreadEvent`]s.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::OpenThread;

use super::find::{self, FindMatch};
use super::{banners, composer, git, panel, queue, requests, terminal, timeline};
use crate::live::Live;
use crate::shell::Shell;
use crate::shell::route::Route;
use crate::theme::Theme;

/// A tab of the right panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelTab {
    Details,
    Changes,
    Files,
    File { path: String, line: Option<u32> },
    Terminal,
    Browser,
    Device,
    Servers,
    Related,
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
}

/// What a thread that was not sent yet starts with. The address says it first
/// (`/new?project=&branch=&worktreePath=`), the branch bar changes it, and the message box
/// sends it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewThread {
    pub project_id: Option<String>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    /// Whether it gets a worktree of its own; `None` until the server's settings are here.
    pub new_worktree: Option<bool>,
    pub start_from_origin: bool,
    /// The tracked repositories that the worktree takes; `None` leaves it to the server.
    pub repositories: Option<Vec<String>>,
}

/// The thread that every part of the page shows.
pub struct ThreadContext {
    environment_id: Option<String>,
    thread_id: Option<String>,
    open: Option<OpenThread>,
    new_thread: NewThread,
    /// The last step diff asked for, and how many were: the diff tab may not exist yet.
    diff: Option<(u64, ToolDiff)>,
    _live: Subscription,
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
            cx.notify();
        });
        Self {
            environment_id,
            thread_id,
            open,
            new_thread: NewThread {
                project_id: route.query("project"),
                branch: route.query("branch"),
                worktree_path: route.query("worktreePath"),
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
fn thread_of(route: &Route) -> (Option<String>, Option<String>) {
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

/// How much taller the headline above the message box makes the space under it.
const HERO_HEIGHT: f32 = 150.;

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
}

impl ThreadPage {
    pub fn new(route: &Route, theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let context = cx.new(|cx| ThreadContext::new(route, cx));
        Self {
            theme,
            git: git::part(&context, window, cx),
            banners: banners::part(&context, window, cx),
            timeline: timeline::part(&context, window, cx),
            find: find::part(&context, window, cx),
            requests: requests::part(&context, window, cx),
            queue: queue::part(&context, window, cx),
            composer: composer::part(&context, window, cx),
            terminal: terminal::drawer(&context, window, cx),
            panel: panel::part(&context, window, cx),
            context,
        }
    }

    pub fn context(&self) -> &Entity<ThreadContext> {
        &self.context
    }
}

impl Render for ThreadPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = self.context.read(cx).thread_id().is_none();
        let chat = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(self.git.clone())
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
            // A new thread has no messages: its message box stands in the middle of the page.
            .when(is_new, |chat| chat.child(div().flex_1().min_h_0()))
            .children(self.requests.clone())
            .children(self.queue.clone())
            .children(self.composer.clone())
            .children(self.terminal.clone())
            .when(is_new, |chat| {
                chat.child(div().flex_1().flex_basis(px(HERO_HEIGHT)).min_h_0())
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
