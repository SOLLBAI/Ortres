//! The pane beside a run (`WorkflowPane.tsx`): a tab per transcript or reference opened from it.
//! Only the tab that shows is mounted.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::ShellState;

use super::look::pressable;
use super::model::{self, AgentShell, Reference};
use super::strings as copy;
use crate::live::Live;
use crate::screens::thread::page::{ThreadContext, ThreadEvent};
use crate::screens::thread::{composer, queue, requests, timeline};
use crate::shell::route::Route;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, IconButton};

/// `workflowPane.logic.ts`
const MOST_TABS: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneTab {
    Thread { thread: String, env: Option<String> },
    Reference { kind: String, key: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneState {
    pub pane: Vec<PaneTab>,
    /// `None` is the last one.
    pub tab: Option<usize>,
}

pub fn active_pane_index(state: &PaneState) -> Option<usize> {
    let last = state.pane.len().checked_sub(1)?;
    Some(state.tab.filter(|at| *at <= last).unwrap_or(last))
}

pub fn active_pane_tab(state: &PaneState) -> Option<&PaneTab> {
    active_pane_index(state).and_then(|at| state.pane.get(at))
}

fn with_active(pane: Vec<PaneTab>, active: usize) -> PaneState {
    let tab = (!pane.is_empty() && active != pane.len() - 1).then_some(active);
    PaneState { pane, tab }
}

pub fn open_pane_tab(state: &PaneState, tab: PaneTab) -> PaneState {
    let mut pane = state.pane.clone();
    if let Some(at) = pane.iter().position(|open| *open == tab) {
        return with_active(pane, at);
    }
    pane.push(tab);
    if pane.len() > MOST_TABS {
        pane.remove(0);
    }
    let last = pane.len() - 1;
    with_active(pane, last)
}

pub fn close_pane_tab(state: &PaneState, index: usize) -> PaneState {
    if index >= state.pane.len() {
        return state.clone();
    }
    let active = active_pane_index(state).unwrap_or(0);
    let mut pane = state.pane.clone();
    pane.remove(index);
    let next = if active > index {
        active - 1
    } else {
        active.min(pane.len().saturating_sub(1))
    };
    with_active(pane, next)
}

/// Opening what already shows closes it.
pub fn toggle_pane_tab(state: &PaneState, tab: PaneTab) -> PaneState {
    match active_pane_index(state) {
        Some(at) if state.pane[at] == tab => close_pane_tab(state, at),
        _ => open_pane_tab(state, tab),
    }
}

/// The chat of one thread, made of the thread page's own parts.
struct Chat {
    thread: String,
    _context: Entity<ThreadContext>,
    timeline: Option<AnyView>,
    requests: Option<AnyView>,
    queue: Option<AnyView>,
    composer: Option<AnyView>,
    _events: Subscription,
}

/// What the pane's buttons ask of the page, which holds the tabs.
#[derive(Clone, Debug)]
pub struct PaneChange(pub PaneState);

pub struct RunPane {
    theme: Theme,
    state: PaneState,
    references: Vec<Reference>,
    /// Whether the run's detail was read, so a tab it does not list can say so.
    read: bool,
    chat: Option<Chat>,
    _live: Subscription,
}

impl EventEmitter<PaneChange> for RunPane {}

/// What the snapshot knows of a thread; `None` while there is no snapshot.
fn thread_row(shell: Option<&ShellState>, thread: &str) -> Option<Option<(String, AgentShell)>> {
    let snapshot = shell?.snapshot.as_ref()?;
    let row = snapshot.threads.iter().find(|row| row.id() == thread);
    Some(match row {
        Some(row) => Some((thread.to_owned(), AgentShell::read(row.value()))),
        // Older settled threads are left out of the snapshot, so one may still be there.
        None if snapshot.older_settled.is_some() => {
            Some((thread.to_owned(), AgentShell::default()))
        }
        None => None,
    })
}

fn environment_id(cx: &App) -> Option<String> {
    let data = Live::get(cx).and_then(Live::data)?;
    Some(data.environment(None).ok()?.id().to_owned())
}

impl RunPane {
    pub fn new(theme: Theme, cx: &mut Context<Self>) -> Self {
        Self {
            theme,
            state: PaneState::default(),
            references: Vec::new(),
            read: false,
            chat: None,
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn set(
        &mut self,
        state: PaneState,
        references: &[Reference],
        read: bool,
        cx: &mut Context<Self>,
    ) {
        if self.state != state || self.references != references || self.read != read {
            self.state = state;
            self.references = references.to_vec();
            self.read = read;
            cx.notify();
        }
    }

    fn reference(&self, kind: &str, key: &str) -> Option<&Reference> {
        self.references
            .iter()
            .find(|it| it.kind == kind && it.key == key)
    }

    fn open_full(thread: &str, cx: &mut App) {
        if let Some(environment) = environment_id(cx) {
            crate::shell::navigate(format!("/{environment}/{thread}"), cx);
        }
    }

    fn chat(&mut self, thread: &str, window: &mut Window, cx: &mut Context<Self>) -> Option<&Chat> {
        if self.chat.as_ref().is_none_or(|chat| chat.thread != thread) {
            let environment = environment_id(cx)?;
            let route = Route::parse(&format!("/{environment}/{thread}"));
            let context = cx.new(|cx| ThreadContext::new(&route, cx));
            let opened = thread.to_owned();
            // The side panels belong to the full thread page, so what opens one leads there.
            let events = cx.subscribe(&context, move |_, _, event, cx| {
                if matches!(event, ThreadEvent::OpenPanel(_)) {
                    Self::open_full(&opened, cx);
                }
            });
            self.chat = Some(Chat {
                thread: thread.to_owned(),
                timeline: timeline::part(&context, window, cx),
                requests: requests::part(&context, window, cx),
                queue: queue::part(&context, window, cx),
                composer: composer::part(&context, window, cx),
                _context: context,
                _events: events,
            });
        }
        self.chat.as_ref()
    }

    fn tab(&self, at: usize, tab: &PaneTab, selected: bool, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let colors = theme.colors;
        let shell = Live::get(cx).and_then(Live::shell);
        let (icon, label) = match tab {
            PaneTab::Thread { thread, .. } => {
                let row = thread_row(shell.as_deref(), thread).flatten();
                let label = match row {
                    Some((_, shell)) => match shell.step {
                        Some(step) => copy::STEP_TRANSCRIPT.replace("{step}", &step),
                        None if shell.title.is_empty() => copy::AGENT.to_owned(),
                        None => shell.title,
                    },
                    None => copy::AGENT.to_owned(),
                };
                (Some(IconName::Bot), label)
            }
            PaneTab::Reference { kind, key } => {
                let label = self.reference(kind, key).map(model::reference_label);
                (None, label.unwrap_or_else(|| kind.clone()))
            }
        };
        let close = IconButton::new(format!("workflow-pane-close-{at}"), IconName::X)
            .label(copy::CLOSE_TAB)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click({
                let view = cx.weak_entity();
                move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        cx.emit(PaneChange(close_pane_tab(&this.state, at)));
                    });
                }
            });
        let picked = tab.clone();
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .max_w(px(224.))
            .rounded(theme.sizes.radius_md)
            .text_xs()
            .when(selected, |this| this.bg(colors.muted))
            .when(!selected, |this| this.text_color(colors.muted_foreground))
            .child(
                pressable(("workflow-pane-tab", at), label.clone(), theme)
                    .role(Role::Tab)
                    .aria_selected(selected)
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .py_1()
                    .pl_2()
                    .pr_1()
                    .children(icon.map(|icon| Icon::new(icon).size_3().flex_shrink_0()))
                    .child(div().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.emit(PaneChange(open_pane_tab(&this.state, picked.clone())));
                    })),
            )
            .child(close)
    }

    fn status(&self, text: &str) -> AnyElement {
        div()
            .p_3()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(text.to_owned())
            .into_any_element()
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(active) = active_pane_tab(&self.state).cloned() else {
            return div().into_any_element();
        };
        match active {
            PaneTab::Thread { thread, .. } => {
                let shell = Live::get(cx).and_then(Live::shell);
                match thread_row(shell.as_deref(), &thread) {
                    None => self.status(copy::LOADING_THREAD),
                    Some(None) => self.status(copy::THREAD_GONE),
                    Some(Some(_)) => match self.chat(&thread, window, cx) {
                        None => self.status(copy::LOADING_THREAD),
                        Some(chat) => div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .child(div().flex_1().min_h_0().children(chat.timeline.clone()))
                            .children(chat.requests.clone())
                            .children(chat.queue.clone())
                            .children(chat.composer.clone())
                            .into_any_element(),
                    },
                }
            }
            PaneTab::Reference { kind, key } => {
                let Some(reference) = self.reference(&kind, &key) else {
                    return self.status(if self.read {
                        copy::NO_LONGER_LISTED
                    } else {
                        copy::LOADING
                    });
                };
                let muted = self.theme.colors.muted_foreground;
                let url = reference.url.clone();
                let about = match &reference.state {
                    Some(state) => format!("{} · {state}", model::reference_label(reference)),
                    None => model::reference_label(reference),
                };
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().child(reference.title.clone()))
                    .child(div().text_xs().text_color(muted).child(about))
                    .children(url.map(|url| {
                        div().child(
                            Button::new("workflow-reference-open")
                                .label(copy::OPEN)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                    }))
                    .into_any_element()
            }
        }
    }
}

impl Render for RunPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let active = active_pane_index(&self.state);
        let tabs: Vec<Div> = self
            .state
            .pane
            .clone()
            .iter()
            .enumerate()
            .map(|(at, tab)| self.tab(at, tab, active == Some(at), cx))
            .collect();
        let full = match active_pane_tab(&self.state) {
            Some(PaneTab::Thread { thread, env: None }) => Some(thread.clone()),
            _ => None,
        };
        let colors = self.theme.colors;
        let body = self.body(window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(self.theme.sizes.workspace_topbar_height)
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .px_2()
                    .child(
                        div()
                            .id("workflow-pane-tabs")
                            .role(Role::TabList)
                            .aria_label(copy::OPEN_BESIDE_THE_RUN)
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .gap_0p5()
                            .overflow_x_scroll()
                            .children(tabs),
                    )
                    .children(full.map(|thread| {
                        IconButton::new("workflow-pane-full", IconName::Maximize2)
                            .label(copy::OPEN_FULL_THREAD)
                            .tooltip(copy::OPEN_FULL_THREAD)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconXs)
                            .on_click(move |_, _, cx| Self::open_full(&thread, cx))
                    }))
                    .child(
                        IconButton::new("workflow-pane-dismiss", IconName::X)
                            .label(copy::CLOSE_THE_PANE)
                            .tooltip(copy::CLOSE_THE_PANE)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconXs)
                            .on_click({
                                let view = cx.weak_entity();
                                move |_, _, cx| {
                                    let _ = view.update(cx, |_, cx| {
                                        cx.emit(PaneChange(PaneState::default()));
                                    });
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .id("workflow-pane-body")
                    .role(Role::TabPanel)
                    .flex_1()
                    .min_h_0()
                    .child(body),
            )
    }
}
