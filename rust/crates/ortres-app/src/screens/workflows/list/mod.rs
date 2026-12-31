//! Screen T8, Workflows: list and editor (issue #4222): the page of `WorkflowsPage.tsx` and
//! `WorkflowRunsView.tsx`, with the runs to pick from, the picked run and the definition files.

mod definitions;
pub mod strings;

#[cfg(test)]
mod tests;

pub use definitions::{Definitions, DiskChange, Files, disk_change};

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use serde_json::Value;

use self::definitions::{Leave, Left};
use crate::data::StreamWatch;
use crate::live::{self, Live};
use crate::screens::workflows::run::model::{self, AgentShell, Detail, ListTab, Node, Snapshot};
use crate::screens::workflows::run::{
    self, FeedEvent, PaneChange, PaneState, PaneTab, RunFeed, RunPane, chip, state_word,
};
use crate::shell::{Guarded, Proceed, Shell};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, Empty, EmptyMediaVariant, InlineButton,
    SegmentedTab, SegmentedTabs,
};

pub const SCREEN_ID: &str = "T8";

/// Set to `true` when `render` draws the real screen.
pub const IMPLEMENTED: bool = true;

/// The web app's `md` and `xl` breakpoints.
const MEDIUM: Pixels = px(768.);
const EXTRA_LARGE: Pixels = px(1280.);
const EVERY_KIND: &str = "*";

/// Draws this screen in the shell's content area.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let theme = shell.theme().clone();
    let route = shell.route();
    let search = route.search().to_owned();
    let run = route.query_value("run");
    let file = route.query_value("file");
    let definitions = file.is_some() || route.query_value("definitions").as_deref() == Some("true");
    shell.guarded_view(
        "main",
        format!("workflows {search}"),
        window,
        cx,
        move |_, cx| {
            let mut page = WorkflowsPage::new(theme, cx);
            page.selected = run;
            if definitions {
                page.open_definitions(file, cx);
            }
            page.follow(cx);
            page
        },
    )
}

pub struct WorkflowsPage {
    theme: Theme,
    /// The live runs; `None` until the server is asked.
    stream: Option<StreamWatch>,
    asking: bool,
    chunks: u64,
    connected: bool,
    snapshot: Option<Arc<Snapshot>>,
    error: Option<String>,
    tab: Option<ListTab>,
    /// Empty for every workflow.
    workflow: String,
    kind: String,
    show_skipped: bool,
    selected: Option<String>,
    pane: PaneState,
    view: View,
    feed: Option<(String, Entity<RunFeed>, Subscription)>,
    run_pane: Entity<RunPane>,
    definitions: Option<(Entity<Definitions>, Subscription, Subscription)>,
    /// Shows recorded data, without a server.
    recorded: bool,
    scroll: UniformListScrollHandle,
    tick: Option<Task<()>>,
    _live: Subscription,
    _pane: Subscription,
}

/// What the list shows of the snapshot with the picks above it.
#[derive(Default)]
pub struct View {
    pub tab: Option<ListTab>,
    pub kind: String,
    pub listed: Vec<Node>,
    pub kinds: Vec<model::QuestionKind>,
    /// The workflows to pick from.
    pub workflows: Vec<String>,
    pub trigger_line: Option<String>,
    pub never_ran: bool,
    pub skipped: usize,
    /// The run the feed shows, and the run it was invoked by.
    pub shown: Option<Node>,
    pub parent: Option<(String, String)>,
    /// The row of the list that stands for it.
    pub current: Option<String>,
}

/// What the person picked above and in the list.
#[derive(Clone, Copy)]
pub struct Picks<'a> {
    pub tab: Option<ListTab>,
    pub workflow: &'a str,
    pub kind: &'a str,
    pub show_skipped: bool,
    pub selected: Option<&'a str>,
}

/// The rules of `WorkflowRunsView`.
pub fn view(snapshot: &Snapshot, picks: Picks<'_>) -> View {
    let selected = picks.selected;
    // A skipped run opened by its link is shown all the same.
    let opened_skipped = snapshot
        .runs
        .iter()
        .any(|run| Some(run.run_id.as_str()) == selected && run.status == "skipped");
    let (visible, skipped) =
        model::listed_runs(&snapshot.runs, picks.show_skipped || opened_skipped);
    let groups = model::group_runs(&snapshot.workflows, &visible, &snapshot.questions);
    let all = model::all_nodes(&groups);
    let find = |id: &str| all.iter().copied().find(|node| node.run.run_id == id);
    let section = groups
        .workflows
        .iter()
        .find(|section| section.name == picks.workflow);
    // A run that another invoked is not in the list itself; the one it is part of stands for it.
    let listed_for = |node: Option<&Node>| -> Option<String> {
        let mut node = node?;
        while let Some(parent) = node.run.parent_run_id.as_deref().and_then(find) {
            node = parent;
        }
        Some(node.run.run_id.clone())
    };
    let chosen = selected.and_then(find);
    // A run opened by its link is shown in a list that has it, so the list never points at nothing.
    let opening = model::default_tab(&groups);
    let row = listed_for(chosen);
    let holds = |tab: ListTab| {
        model::list_of(&groups, tab)
            .iter()
            .any(|node| Some(&node.run.run_id) == row.as_ref())
    };
    let tab = picks.tab.unwrap_or_else(|| {
        if selected.is_none() || holds(opening) {
            opening
        } else if holds(ListTab::Running) {
            ListTab::Running
        } else {
            ListTab::All
        }
    });
    let of_workflow: Vec<&Node> = model::list_of(&groups, tab)
        .into_iter()
        .filter(|node| section.is_none_or(|section| model::involves(node, &section.name)))
        .collect();
    // The pick stays when its last question is answered: the rest must not appear in its place.
    let kind = if tab == ListTab::NeedsYou {
        picks.kind
    } else {
        EVERY_KIND
    };
    let kinds = if tab == ListTab::NeedsYou {
        model::question_kinds(
            &snapshot.workflows,
            &of_workflow,
            (kind != EVERY_KIND).then_some(kind),
        )
    } else {
        Vec::new()
    };
    let asks = |node: &Node| model::asking_kind(&snapshot.workflows, &[node], kind).is_some();
    let listed: Vec<&Node> = of_workflow
        .into_iter()
        .filter(|node| kind == EVERY_KIND || asks(node) || Some(&node.run.run_id) == row.as_ref())
        .collect();
    // With no run named, the one shown is one the list has: with a kind picked, one that asks it.
    let shown = if selected.is_some() {
        chosen
    } else if kind == EVERY_KIND {
        model::default_run_id(&groups).and_then(find)
    } else {
        model::asking_kind(&snapshot.workflows, &listed, kind)
    };
    let parent = shown
        .and_then(|node| node.run.parent_run_id.as_deref())
        .and_then(find)
        .map(|node| (node.run.run_id.clone(), node.run.title.clone()));
    let current = listed_for(shown);
    View {
        tab: Some(tab),
        kind: kind.to_owned(),
        listed: listed.into_iter().cloned().collect(),
        kinds,
        workflows: groups
            .workflows
            .iter()
            .map(|section| section.name.clone())
            .collect(),
        trigger_line: section.map(model::trigger_line),
        never_ran: section.is_some_and(|section| section.never_ran),
        skipped: if opened_skipped { 0 } else { skipped },
        parent,
        current,
        shown: shown.cloned(),
    }
}

fn workflows_on(config: Option<Arc<Value>>) -> Option<bool> {
    let settings = config?.get("settings")?.get("workflowsEnabled").cloned();
    Some(settings.and_then(|it| it.as_bool()) == Some(true))
}

/// The key that says a run's steps must be read again.
fn refresh_key(snapshot: &Snapshot, run: &str) -> String {
    let mut key: Vec<String> = snapshot
        .runs
        .iter()
        .filter(|it| it.run_id == run || it.parent_run_id.as_deref() == Some(run))
        .map(|it| format!("{}@{}", it.run_id, it.updated_at))
        .collect();
    key.sort();
    key.join("|")
}

impl WorkflowsPage {
    pub fn new(theme: Theme, cx: &mut Context<Self>) -> Self {
        let live = cx.observe_global::<Live>(|this, cx| this.follow(cx));
        let run_pane = cx.new(|cx| RunPane::new(theme.clone(), cx));
        let pane = cx.subscribe(&run_pane, |this, _, change: &PaneChange, cx| {
            this.pane = change.0.clone();
            this.sync(cx);
        });
        Self {
            theme,
            stream: None,
            asking: false,
            chunks: 0,
            connected: false,
            snapshot: None,
            error: None,
            tab: None,
            workflow: String::new(),
            kind: EVERY_KIND.to_owned(),
            show_skipped: false,
            selected: None,
            pane: PaneState::default(),
            view: View::default(),
            feed: None,
            run_pane,
            definitions: None,
            recorded: false,
            scroll: UniformListScrollHandle::new(),
            tick: None,
            _live: live,
            _pane: pane,
        }
    }

    /// Shows recorded data as it was read at `now`.
    pub fn record(
        &mut self,
        snapshot: Snapshot,
        selected: Option<&str>,
        detail: Detail,
        shells: std::collections::HashMap<String, AgentShell>,
        now: i64,
        cx: &mut Context<Self>,
    ) {
        self.recorded = true;
        self.snapshot = Some(Arc::new(snapshot));
        self.selected = selected.map(str::to_owned);
        self.sync(cx);
        if let Some((_, feed, _)) = &self.feed {
            feed.update(cx, |feed, cx| feed.record(detail, shells, now, cx));
        }
    }

    /// Asks for the runs once there is a server, and again after it was away.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let connected =
            Live::get(cx).and_then(Live::connection) == Some(ConnectionStatus::Connected);
        if connected && !self.connected {
            // A stream does not outlive the connection it came over.
            self.stream = None;
            self.error = None;
        }
        self.connected = connected;
        let on = workflows_on(Live::get(cx).and_then(Live::server_config));
        if connected && on == Some(true) && self.stream.is_none() && !self.asking {
            self.asking = true;
            self.chunks = 0;
            live::run(
                cx,
                |data| async move { data.subscribe_workflows(None).await },
                |this, stream, cx| {
                    this.asking = false;
                    match stream {
                        Ok(stream) => {
                            this.stream = Some(stream);
                            this.read_stream(cx);
                        }
                        Err(error) => {
                            this.error =
                                Some(crate::screens::thread::panel::shared::failure(&error));
                        }
                    }
                    cx.notify();
                },
            );
        }
        self.read_stream(cx);
        cx.notify();
    }

    fn read_stream(&mut self, cx: &mut Context<Self>) {
        let Some(stream) = &self.stream else {
            return;
        };
        if let Some(error) = stream.error() {
            self.error = Some(error);
        }
        let state = stream.state();
        if state.chunks == self.chunks && self.snapshot.is_some() {
            return;
        }
        self.chunks = state.chunks;
        let Some(latest) = state.latest else {
            return;
        };
        match serde_json::from_value::<Snapshot>(latest) {
            Ok(snapshot) => {
                if let Some((definitions, ..)) = &self.definitions {
                    let revision = snapshot.definition.as_ref().map_or(0, |it| it.revision);
                    definitions.update(cx, |it, cx| it.revised(revision, cx));
                }
                self.snapshot = Some(Arc::new(snapshot));
                self.sync(cx);
            }
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    fn picks(&self) -> Picks<'_> {
        Picks {
            tab: self.tab,
            workflow: &self.workflow,
            kind: &self.kind,
            show_skipped: self.show_skipped,
            selected: self.selected.as_deref(),
        }
    }

    /// Brings the list, the feed and the pane to the snapshot and the picks.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        self.view = view(&snapshot, self.picks());
        match self.view.shown.clone() {
            None => self.feed = None,
            Some(node) => {
                let id = node.run.run_id.clone();
                if self.feed.as_ref().is_none_or(|(shown, ..)| *shown != id) {
                    let theme = self.theme.clone();
                    let parent = self.view.parent.clone();
                    let feed = cx.new(|cx| RunFeed::new(theme, node.clone(), parent, cx));
                    let events = cx.subscribe(&feed, Self::on_feed);
                    // The pane shows the references the feed read.
                    let read = cx.observe(&feed, |this, _, cx| this.sync_pane(cx));
                    let events = Subscription::join(events, read);
                    self.feed = Some((id.clone(), feed, events));
                }
                if let Some((_, feed, _)) = &self.feed
                    && !self.recorded
                {
                    let key = refresh_key(&snapshot, &id);
                    let parent = self.view.parent.clone();
                    feed.update(cx, |feed, cx| feed.follow(node, parent, key, cx));
                }
            }
        }
        self.sync_pane(cx);
        cx.notify();
    }

    fn sync_pane(&mut self, cx: &mut Context<Self>) {
        let (references, read, has_back) = match &self.feed {
            Some((_, feed, _)) => {
                let feed = feed.read(cx);
                (feed.references().to_vec(), feed.has_detail(), feed.has_back)
            }
            None => (Vec::new(), false, false),
        };
        let pane = self.pane.clone();
        self.run_pane
            .update(cx, |it, cx| it.set(pane, &references, read, cx));
        if let Some((_, feed, _)) = &self.feed {
            let tab = run::active_pane_tab(&self.pane).cloned();
            let back = self.selected.is_some();
            if has_back != back {
                feed.update(cx, |feed, cx| {
                    feed.has_back = back;
                    cx.notify();
                });
            }
            feed.update(cx, |feed, cx| feed.set_shown_tab(tab, cx));
        }
    }

    fn on_feed(&mut self, _: Entity<RunFeed>, event: &FeedEvent, cx: &mut Context<Self>) {
        match event {
            FeedEvent::Select(run) => self.select(run.clone(), cx),
            FeedEvent::OpenThread(thread) => self.toggle(
                PaneTab::Thread {
                    thread: thread.thread_id.clone(),
                    env: thread.environment_id.clone(),
                },
                cx,
            ),
            FeedEvent::OpenReference(reference) => self.toggle(
                PaneTab::Reference {
                    kind: reference.kind.clone(),
                    key: reference.key.clone(),
                },
                cx,
            ),
        }
    }

    /// Opening something pins the run it is from, so the pane keeps to the run it belongs to.
    fn toggle(&mut self, tab: PaneTab, cx: &mut Context<Self>) {
        self.selected = self.view.shown.as_ref().map(|node| node.run.run_id.clone());
        self.pane = run::toggle_pane_tab(&self.pane, tab);
        self.sync(cx);
    }

    /// What is open beside the run belongs to it: picking another one closes it.
    pub fn select(&mut self, run: Option<String>, cx: &mut Context<Self>) {
        self.selected = run;
        self.pane = PaneState::default();
        self.sync(cx);
    }

    fn pick_tab(&mut self, tab: ListTab, cx: &mut Context<Self>) {
        self.tab = Some(tab);
        self.sync(cx);
    }

    fn pick_kind(&mut self, kind: String, cx: &mut Context<Self>) {
        self.kind = kind;
        // Held here, so answering the kind's last question does not move the list on.
        self.tab = Some(ListTab::NeedsYou);
        self.sync(cx);
        let (Some(snapshot), Some(_)) = (self.snapshot.clone(), &self.selected) else {
            return;
        };
        if self.kind == EVERY_KIND {
            return;
        }
        // The open run would keep another kind's question beside the narrowed list, so the
        // pick moves to a run that asks this kind, or to none.
        let asking = |nodes: &[&Node]| {
            model::asking_kind(&snapshot.workflows, nodes, &self.kind)
                .map(|node| node.run.run_id.clone())
        };
        let shown: Vec<&Node> = self.view.shown.iter().collect();
        if asking(&shown).is_some_and(|id| Some(&id) == self.selected.as_ref()) {
            return;
        }
        let listed: Vec<&Node> = self
            .view
            .listed
            .iter()
            .filter(|node| !node.questions.is_empty() || !node.children.is_empty())
            .collect();
        let next = asking(&listed);
        self.select(next, cx);
    }

    fn open_row(&mut self, run: String, cx: &mut Context<Self>) {
        let kind = self.view.kind.clone();
        let mut run = run;
        if kind != EVERY_KIND
            && let Some(snapshot) = &self.snapshot
        {
            // Once its question is answered the run waits in no list: the list stays here.
            self.tab = Some(ListTab::NeedsYou);
            // A run listed for a question a run it invoked asks opens on that run.
            let row = self.view.listed.iter().find(|node| node.run.run_id == run);
            let asking = row.and_then(|row| model::asking_kind(&snapshot.workflows, &[row], &kind));
            if let Some(asking) = asking {
                run = asking.run.run_id.clone();
            }
        }
        self.select(Some(run), cx);
    }

    pub fn open_definitions(&mut self, file: Option<String>, cx: &mut Context<Self>) {
        match &self.definitions {
            Some((definitions, ..)) => definitions.update(cx, |it, cx| it.open(file, cx)),
            None => {
                let theme = self.theme.clone();
                let definitions = cx.new(|cx| Definitions::new(theme, file, cx));
                // The header holds its status and actions.
                let drawn = cx.observe(&definitions, |_, _, cx| cx.notify());
                let left = cx.subscribe(&definitions, |this, _, _: &Left, cx| {
                    this.definitions = None;
                    cx.notify();
                });
                self.definitions = Some((definitions, drawn, left));
            }
        }
        cx.notify();
    }

    /// What the page was last drawn with.
    #[cfg(test)]
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    #[cfg(test)]
    pub fn begin_draft(&mut self, cx: &mut Context<Self>) {
        self.open_definitions(None, cx);
        if let Some((definitions, ..)) = &self.definitions {
            definitions.update(cx, |it, _| it.begin_draft());
        }
        cx.notify();
    }

    /// The breadcrumb asks the editor first, which asks about a draft.
    fn leave(&mut self, to: Leave, cx: &mut Context<Self>) {
        if let Some((definitions, ..)) = &self.definitions {
            definitions.update(cx, |it, cx| it.leave(to, cx));
        }
    }

    /// The times in the list move by the minute.
    fn follow_tick(&mut self, cx: &mut Context<Self>) {
        if self.recorded || self.tick.is_some() || self.snapshot.is_none() {
            return;
        }
        self.tick = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(60))
                .await;
            let _ = this.update(cx, |this, cx| {
                this.tick = None;
                cx.notify();
            });
        }));
    }
}

/// `useBlocker` of `WorkflowDefinitionEditor`.
impl Guarded for WorkflowsPage {
    fn unsaved(&self, cx: &App) -> bool {
        let definitions = self.definitions.as_ref();
        definitions.is_some_and(|(it, ..)| it.read(cx).dirty(cx))
    }

    fn ask_leave(&mut self, go: Proceed, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((definitions, ..)) = &self.definitions {
            definitions.update(cx, |it, cx| it.ask_away(go, cx));
        }
    }
}

/// The breadcrumb above the page, with what the level below offers on the right.
impl WorkflowsPage {
    fn crumb(
        &self,
        id: &'static str,
        label: &'static str,
        to: Leave,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = self.theme.colors.muted_foreground;
        let foreground = self.theme.colors.foreground;
        run::pressable(id, label, &self.theme)
            .text_color(muted)
            .hover(move |style| style.text_color(foreground))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.leave(to, cx)))
            .into_any_element()
    }

    fn header(&mut self, can_open_files: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = self.theme.colors;
        let file = self
            .definitions
            .as_ref()
            .and_then(|(it, ..)| it.read(cx).file().map(str::to_owned));
        let editing = self.definitions.is_some();
        let separator = || div().text_color(colors.icon_muted).child("/");
        let mut crumbs = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_3()
            .text_sm()
            .font_weight(FontWeight::MEDIUM);
        if editing {
            crumbs = crumbs
                .child(self.crumb("workflows-crumb", strings::WORKFLOWS, Leave::Runs, cx))
                .child(separator())
                .child(if file.is_some() {
                    self.crumb("definitions-crumb", strings::DEFINITIONS, Leave::Files, cx)
                } else {
                    div().child(strings::DEFINITIONS).into_any_element()
                });
        } else {
            crumbs = crumbs.child(div().child(strings::WORKFLOWS));
        }
        if let Some(file) = file {
            crumbs = crumbs.child(separator()).child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(self.theme.typography.code_font_family.clone())
                    .child(file),
            );
        }
        let actions = self
            .definitions
            .as_ref()
            .map(|(it, ..)| it.clone())
            .map(|it| it.update(cx, |it, cx| it.actions(cx)));
        div()
            .id("workflows-header")
            .aria_label(strings::WORKFLOWS_BREADCRUMB)
            .h(self.theme.sizes.workspace_topbar_height)
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap_3()
            .px(self.theme.sizes.workspace_gutter_sm)
            .border_b_1()
            .border_color(colors.border)
            .child(crumbs)
            .children(actions)
            .when(can_open_files && !editing, |header| {
                header.child(
                    Button::new("workflow-definitions")
                        .icon(IconName::FileCodeCorner)
                        .label(strings::DEFINITIONS)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| this.open_definitions(None, cx))),
                )
            })
    }

    fn list_column(&self, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let view = &self.view;
        let tab = view.tab.unwrap_or(ListTab::All);
        let tab_id = match tab {
            ListTab::NeedsYou => "needs-you",
            ListTab::Running => "running",
            ListTab::All => "all",
        };
        let page = cx.weak_entity();
        let tabs = SegmentedTabs::new(
            "workflow-tabs",
            vec![
                SegmentedTab::new("needs-you", strings::NEEDS_YOU),
                SegmentedTab::new("running", strings::RUNNING),
                SegmentedTab::new("all", strings::ALL),
            ],
            tab_id,
        )
        .aria_label(strings::WHICH_RUNS)
        .on_change(move |id, _, cx| {
            let tab = match id {
                "needs-you" => ListTab::NeedsYou,
                "running" => ListTab::Running,
                _ => ListTab::All,
            };
            let _ = page.update(cx, |this, cx| this.pick_tab(tab, cx));
        });
        let mut top = div().flex().flex_col().gap_2().p_2().pb_1().child(tabs);
        if view.workflows.len() > 1 {
            let page = cx.weak_entity();
            let every =
                strings::ALL_COUNT_WORKFLOWS.replace("{count}", &view.workflows.len().to_string());
            top = top.child(
                Choice::new("workflow-filter", self.workflow.clone())
                    .aria_label(strings::WORKFLOW_PICKER)
                    .option("", every)
                    .options(
                        view.workflows
                            .iter()
                            .map(|name| (name.clone(), name.clone())),
                    )
                    .on_pick(move |name, _, cx| {
                        let _ = page.update(cx, |this, cx| {
                            this.workflow = name.to_string();
                            this.sync(cx);
                        });
                    }),
            );
        }
        let label = |kind: &model::QuestionKind| {
            kind.label
                .clone()
                .unwrap_or_else(|| strings::OTHER.to_owned())
        };
        if !view.kinds.is_empty() {
            let page = cx.weak_entity();
            top = top.child(
                Choice::new("workflow-kind", view.kind.clone())
                    .aria_label(strings::KIND_OF_QUESTION)
                    .option(EVERY_KIND, strings::ALL_KINDS)
                    .options(
                        view.kinds.iter().map(|kind| {
                            (kind.kind.clone(), format!("{} {}", label(kind), kind.count))
                        }),
                    )
                    .on_pick(move |kind, _, cx| {
                        let _ = page.update(cx, |this, cx| this.pick_kind(kind.to_string(), cx));
                    }),
            );
            if view.kind == EVERY_KIND {
                let line: Vec<String> = view
                    .kinds
                    .iter()
                    .map(|kind| format!("{} {}", label(kind), kind.count))
                    .collect();
                top = top.child(note(line.join(" · "), theme));
            }
        }
        if let Some(line) = &view.trigger_line {
            top = top.child(note(line.clone(), theme));
        }
        let empty = view.listed.is_empty().then(|| {
            let text = if view.never_ran {
                strings::NOT_RUN_YET
            } else if view.kind != EVERY_KIND {
                strings::NO_QUESTIONS
            } else {
                match tab {
                    ListTab::NeedsYou => strings::NOTHING_WAITS,
                    ListTab::Running => strings::NOTHING_RUNNING,
                    ListTab::All => strings::NO_RUNS_YET,
                }
            };
            div()
                .px_2()
                .py_6()
                .text_center()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(text)
        });
        let rows = uniform_list(
            "workflow-runs",
            view.listed.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| this.row(index, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .px_2()
        .size_full();
        let skipped = (tab == ListTab::All && view.skipped > 0).then(|| {
            let text = if self.show_skipped {
                strings::HIDE_SKIPPED.to_owned()
            } else {
                strings::SHOW_SKIPPED.replace("{count}", &view.skipped.to_string())
            };
            div().flex().justify_center().py_2().child(
                Button::new("workflow-skipped")
                    .label(text)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_skipped = !this.show_skipped;
                        this.sync(cx);
                    })),
            )
        });
        div()
            .h_full()
            .flex()
            .flex_col()
            .child(top)
            .child(
                div()
                    .id("workflow-run-list")
                    .role(Role::Navigation)
                    .aria_label(strings::WORKFLOW_RUNS)
                    .flex_1()
                    .min_h_0()
                    .pt_1()
                    .children(empty)
                    .when(!view.listed.is_empty(), |list| {
                        list.child(rows).vertical_scrollbar(&self.scroll)
                    }),
            )
            .children(skipped)
    }

    /// A run in the thread list's own shape: which workflow, its state, and what it is at.
    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(node) = self.view.listed.get(index) else {
            return div().into_any_element();
        };
        let theme = &self.theme;
        let colors = theme.colors;
        let current = self.view.current.as_ref() == Some(&node.run.run_id);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |it| it.as_millis() as i64);
        let when = model::relative_label(&node.run.updated_at, now);
        let id = node.run.run_id.clone();
        let line = |text: String| div().min_w_0().flex_1().truncate().child(text);
        div()
            .pb_0p5()
            .child(
                run::pressable(("workflow-run", index), node.run.title.clone(), theme)
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .px_2()
                    .py_1p5()
                    .rounded(theme.sizes.radius_lg)
                    .when(current, |row| row.bg(colors.accent))
                    .when(!current, |row| {
                        row.hover(move |style| style.bg(colors.accent.opacity(0.5)))
                    })
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(chip(&node.run.workflow, theme))
                            .child(line(node.run.workflow.clone()))
                            .child(state_word(node, theme)),
                    )
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .text_sm()
                            .line_height(px(20.))
                            .text_color(colors.foreground)
                            .child(line(node.run.title.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .gap_1p5()
                            .text_xs()
                            .line_height(px(16.))
                            .text_color(colors.muted_foreground)
                            .child(line(model::run_now(node)))
                            .child(div().flex_shrink_0().child(when)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_row(id.clone(), cx))),
            )
            .into_any_element()
    }

    fn not_here(&self, cx: &mut Context<Self>) -> Empty {
        workflows_empty("workflow-not-here", strings::RUN_NOT_HERE)
            .description(strings::NO_RUN_WITH_THAT_LINK)
            .action(
                Button::new("workflow-back-to-runs")
                    .label(strings::BACK_TO_THE_RUNS)
                    .variant(ButtonVariant::Link)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _, _, cx| this.select(None, cx))),
            )
    }

    fn runs(&mut self, width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme.clone();
        let colors = theme.colors;
        if let Some(error) = &self.error
            && self.snapshot.is_none()
        {
            return centered(
                workflows_empty("workflow-error", strings::COULD_NOT_LOAD_RUNS)
                    .description(error.clone()),
            );
        }
        let Some(snapshot) = self.snapshot.clone() else {
            return loading(strings::LOADING_RUNS, &theme);
        };
        // A broken file is said even where nothing has run, or its workflows would seem missing.
        let problem = snapshot
            .definition
            .as_ref()
            .and_then(|it| it.problem.as_ref())
            .map(|_| {
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.destructive.opacity(0.04))
                    .text_xs()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.error_foreground)
                            .child(strings::A_FILE_HAS_A_PROBLEM),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(colors.muted_foreground)
                            .child(strings::LAST_VERSION_RUNS),
                    )
                    .child(
                        Button::new("workflow-open-file")
                            .label(strings::OPEN_THE_FILE)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.open_definitions(None, cx)),
                            ),
                    )
            });
        let column = div().size_full().flex().flex_col().children(problem);
        if snapshot.runs.is_empty() && snapshot.workflows.is_empty() {
            let empty = if self.selected.is_some() {
                centered(self.not_here(cx))
            } else {
                centered(
                    workflows_empty("workflow-none", strings::NO_RUNS_TITLE)
                        .description(strings::WORKFLOW_TIES)
                        .action(
                            div()
                                .flex()
                                .justify_center()
                                .gap_3()
                                .child(
                                    InlineButton::new("workflow-write", strings::DEFINITIONS)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.open_definitions(None, cx);
                                        })),
                                )
                                .child(
                                    InlineButton::new("workflow-guide", strings::READ_THE_GUIDE)
                                        .on_click(|_, _, cx| cx.open_url(strings::GUIDE_URL)),
                                ),
                        ),
                )
            };
            return column.child(empty).into_any_element();
        }
        let medium = width >= MEDIUM;
        let has_pane = !self.pane.pane.is_empty();
        let show_list = if has_pane {
            width >= EXTRA_LARGE || (!medium && self.selected.is_none())
        } else {
            medium || self.selected.is_none()
        };
        let show_feed = medium || self.selected.is_some();
        let list = show_list.then(|| {
            self.list_column(cx).flex_shrink_0().map(|column| {
                if medium {
                    column.w(px(288.)).border_r_1().border_color(colors.border)
                } else {
                    column.w_full()
                }
            })
        });
        let feed = show_feed.then(|| {
            let shown = match &self.feed {
                Some((_, feed, _)) => Some(feed.clone().into_any_element()),
                None if self.selected.is_some() => Some(centered(self.not_here(cx))),
                None => None,
            };
            div().flex_1().min_w_0().h_full().children(shown)
        });
        column
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .children(list)
                    .children(feed),
            )
            .into_any_element()
    }
}

fn note(text: String, theme: &Theme) -> Div {
    div()
        .px_1()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(text)
}

fn workflows_empty(id: &'static str, title: &'static str) -> Empty {
    Empty::new(id)
        .icon(Icon::new(IconName::Workflow), EmptyMediaVariant::Icon)
        .title(title)
}

fn centered(content: impl IntoElement) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .child(content)
        .into_any_element()
}

fn loading(text: &'static str, theme: &Theme) -> AnyElement {
    div()
        .p_6()
        .text_sm()
        .text_color(theme.colors.muted_foreground)
        .child(text)
        .into_any_element()
}

impl Render for WorkflowsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let width = window.viewport_size().width;
        let theme = self.theme.clone();
        let data = Live::get(cx).and_then(Live::data).is_some();
        let on = workflows_on(Live::get(cx).and_then(Live::server_config));
        let usable = self.recorded || (data && on == Some(true));
        let has_pane = usable && !self.pane.pane.is_empty() && self.definitions.is_none();
        self.follow_tick(cx);
        let body = if let Some((definitions, ..)) = &self.definitions {
            definitions.clone().into_any_element()
        } else if self.recorded || (data && on == Some(true)) {
            self.runs(width, cx)
        } else if !data {
            centered(
                workflows_empty("workflow-no-server", strings::NO_ENVIRONMENT_CONNECTED)
                    .description(strings::CONNECT_ENVIRONMENT),
            )
        } else if on == Some(false) {
            centered(
                workflows_empty("workflow-off", strings::WORKFLOWS_OFF)
                    .description(strings::TURN_THEM_ON)
                    .action(
                        InlineButton::new("workflow-labs", strings::SETTINGS_LABS).on_click(
                            |_, _, cx| crate::shell::navigate(strings::SETTINGS_LABS_PATH, cx),
                        ),
                    ),
            )
        } else {
            loading(strings::LOADING_RUNS, &theme)
        };
        let medium = width >= MEDIUM;
        let page = (!has_pane || medium).then(|| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(self.header(usable, cx))
                .child(div().flex_1().min_h_0().child(body))
        });
        let pane = has_pane.then(|| {
            div()
                .id("workflow-beside")
                .aria_label(strings::BESIDE_THE_RUN)
                .h_full()
                .flex_shrink_0()
                .map(|pane| {
                    if medium {
                        pane.w((width / 2.).min(px(672.)))
                            .border_l_1()
                            .border_color(theme.colors.border)
                    } else {
                        pane.w_full()
                    }
                })
                .child(self.run_pane.clone())
        });
        div()
            .size_full()
            .flex()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .children(page)
            .children(pane)
    }
}
