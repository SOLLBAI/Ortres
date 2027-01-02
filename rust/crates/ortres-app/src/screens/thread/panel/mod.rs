//! The right panel of a thread: its tabs, its width and what each tab shows
//! (`apps/web/src/components/RightPanelTabs.tsx`).

pub mod browser;
pub mod details;
pub mod device;
pub mod diff;
pub mod file;
pub mod files;
pub mod linked;
mod pages;
mod proactive;
pub mod recorded;
pub mod related;
pub mod servers;
pub mod shared;
mod side;
mod strings;
mod tabs;
mod tree;

#[cfg(test)]
pub(crate) mod tests;

use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::file::FileView;
use self::shared::{is_sheet, may, menu_button, tool_button};
use self::side::SideChat;
use self::tabs::{PREFERENCE, Tabs, same_tab, title};
use super::composer::side::{Gate, gate};
use super::page::{Layout, PanelTab, ThreadContext, ThreadEvent};
use crate::data::ORCHESTRATION_OPERATE;
use crate::live::commands::dispatch;
use crate::live::{self, Live};
use crate::screens::pull_requests::detail::PullRequestScreen;
use crate::screens::pull_requests::detail::model::Target;
use crate::shell::route::Route;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton};

pub const SCREEN_ID: &str = "C5";
pub const IMPLEMENTED: bool = true;

const SAVE_AFTER: Duration = Duration::from_millis(400);
const RESIZE_STEP: f32 = 24.;

/// The panel is a part of the thread page, so its address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`).
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    context.read(cx).work_id()?;
    let context = context.clone();
    Some(cx.new(|cx| PanelView::new(context, window, cx)).into())
}

/// The dragged edge of the panel. Nothing is drawn under the pointer.
struct Edge;

impl Render for Edge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// A dragged tab, by its place.
struct DraggedTab {
    index: usize,
    title: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        div()
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_md)
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .text_xs()
            .child(self.title.clone())
    }
}

pub struct PanelView {
    context: Entity<ThreadContext>,
    /// Names the thread in the preferences.
    thread: String,
    tabs: Tabs,
    /// The tabs that other folders fill. One without a view is not offered.
    others: Vec<(PanelTab, AnyView)>,
    changes: Option<AnyView>,
    /// Whether the diff was the tab in front at the last change.
    diff_in_front: bool,
    files: Option<AnyView>,
    open_files: Vec<(String, Entity<FileView>)>,
    side_chats: Vec<(String, Entity<SideChat>)>,
    /// The pull request pages, by the query of their address.
    open_requests: Vec<(String, Entity<PullRequestScreen>)>,
    focus: FocusHandle,
    /// The row the arrow keys are on while no tab is open.
    chosen: usize,
    /// The tabs closed in this thread, the latest last, so a shortcut can bring one back.
    closed: Vec<PanelTab>,
    save: Option<Task<()>>,
    /// The presses of the title bar's button that were answered.
    pressed: u32,
    /// How often the user has changed the panel.
    user_changes: u64,
    observed: proactive::Observed,
    _news: Subscription,
    _events: Subscription,
    _keys: Subscription,
    _layout: Subscription,
}

impl PanelView {
    fn new(context: Entity<ThreadContext>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        type Part = fn(&Entity<ThreadContext>, &mut Window, &mut App) -> Option<AnyView>;
        let parts: [(PanelTab, Part); 6] = [
            (PanelTab::Browser, browser::part),
            (PanelTab::Terminal, super::terminal::part),
            (PanelTab::Device, device::part),
            (PanelTab::Servers, servers::part),
            (PanelTab::Related, linked::part),
            (PanelTab::Details, details::part),
        ];
        let others: Vec<(PanelTab, AnyView)> = parts
            .into_iter()
            .filter_map(|(tab, part)| Some((tab, part(&context, window, cx)?)))
            .collect();
        let thread = {
            let context = context.read(cx);
            format!(
                "{}/{}",
                context.server_environment_id(cx).unwrap_or_default(),
                context.work_id().unwrap_or_default()
            )
        };
        let mut tabs = Tabs::read(stored(cx).as_ref(), &thread, |tab| is_known(tab, &others));
        let work = context.read(cx).work_id().unwrap_or_default().to_owned();
        if cx
            .try_global::<Layout>()
            .is_some_and(|layout| layout.opening_panels.contains(&work))
        {
            cx.default_global::<Layout>().opening_panels.remove(&work);
            tabs.open = true;
        }
        let events = cx.subscribe_in(&context, window, |this, _, event, window, cx| {
            // The terminal's drawer takes the terminals over when a command opens it.
            if let ThreadEvent::Command(command) = event
                && command.starts_with("terminal.")
                && let Some(index) = this.tabs.tabs.iter().position(|t| *t == PanelTab::Terminal)
            {
                this.edit(|tabs| tabs.close(index), cx);
            }
            // The terminal's drawer answers for terminals that something opens.
            if let ThreadEvent::OpenPanel(tab) = event
                && *tab != PanelTab::Terminal
            {
                this.show(tab.clone(), window, cx);
            }
        });
        let keys = cx.observe_keystrokes(|this, event, window, cx| {
            if event.action.is_none() {
                this.shortcut(&event.keystroke, window, cx);
            }
        });
        let layout = cx.observe_global_in::<Layout>(window, Self::follow_layout);
        let news = cx.observe_in(&context, window, |this, _, window, cx| {
            this.look_for_news(window, cx);
        });
        let mut panel = Self {
            context,
            thread,
            tabs,
            others,
            changes: None,
            diff_in_front: false,
            files: None,
            open_files: Vec::new(),
            side_chats: Vec::new(),
            open_requests: Vec::new(),
            focus: cx.focus_handle(),
            chosen: 0,
            closed: Vec::new(),
            save: None,
            pressed: cx
                .try_global::<Layout>()
                .map_or(0, |layout| layout.right_presses),
            user_changes: 0,
            observed: proactive::Observed::default(),
            _news: news,
            _events: events,
            _keys: keys,
            _layout: layout,
        };
        panel.publish(cx);
        panel.watch_pages(cx);
        for (_, view) in &panel.others {
            if let Ok(device) = view.clone().downcast::<device::DeviceView>() {
                cx.subscribe(&device, |this: &mut Self, _, _: &device::CloseTab, cx| {
                    let held = this
                        .tabs
                        .tabs
                        .iter()
                        .position(|tab| *tab == PanelTab::Device);
                    if let Some(index) = held {
                        this.edit(|tabs| tabs.close(index), cx);
                    }
                })
                .detach();
            }
        }
        panel.sync_streams(cx);
        panel.look_for_news(window, cx);
        panel
    }

    /// Tells the tabs with a live picture whether they are looked at, so hidden ones stop it.
    fn sync_streams(&mut self, cx: &mut Context<Self>) {
        let in_front = self.tabs.open && self.tabs.current() == Some(&PanelTab::Changes);
        if in_front && !std::mem::replace(&mut self.diff_in_front, in_front) {
            let diff = self.changes.clone();
            if let Some(Ok(diff)) = diff.map(|view| view.downcast::<diff::DiffPanel>()) {
                diff.update(cx, diff::DiffPanel::shown_again);
            }
        }
        self.diff_in_front = in_front;
        for (tab, view) in &self.others {
            let present = self.tabs.tabs.iter().any(|held| same_tab(held, tab));
            let shown = self.tabs.open && self.tabs.current() == Some(tab);
            if let Ok(browser) = view.clone().downcast::<browser::BrowserView>() {
                self.sync_page(&browser, cx);
            } else if let Ok(device) = view.clone().downcast::<device::DeviceView>() {
                device.update(cx, |device, cx| device.set_panel(present, shown, cx));
            }
        }
    }

    pub fn tabs(&self) -> &[PanelTab] {
        &self.tabs.tabs
    }

    pub fn is_open(&self) -> bool {
        self.tabs.open
    }

    pub fn show(&mut self, tab: PanelTab, window: &mut Window, cx: &mut Context<Self>) {
        if !is_known(&tab, &self.others) {
            return;
        }
        // The entry of the list starts a side chat; its tab opens once it is there.
        if matches!(&tab, PanelTab::SideChat { thread } if thread.is_empty()) {
            let start = ThreadEvent::Command("side_chat.open");
            self.context.update(cx, |_, cx| cx.emit(start));
            return;
        }
        if let PanelTab::File {
            path,
            line: Some(line),
        } = &tab
            && let Some((_, view)) = self.open_files.iter().find(|(held, _)| held == path)
        {
            let line = *line;
            view.update(cx, |view, cx| view.reveal(line, window, cx));
        }
        self.tabs.show(tab);
        self.changed(cx);
    }

    /// Redraws, and saves the layout once nothing changed for a moment.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.user_changes += 1;
        self.open_files.retain(|(path, _)| {
            self.tabs
                .tabs
                .iter()
                .any(|tab| matches!(tab, PanelTab::File { path: open, .. } if open == path))
        });
        self.side_chats.retain(|(thread, _)| {
            self.tabs
                .tabs
                .iter()
                .any(|tab| matches!(tab, PanelTab::SideChat { thread: open } if open == thread))
        });
        self.open_requests.retain(|(query, _)| {
            self.tabs.tabs.iter().any(
                |tab| matches!(tab, PanelTab::PullRequest { query: open, .. } if open == query),
            )
        });
        self.sync_streams(cx);
        self.publish(cx);
        cx.notify();
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                let value = this.tabs.write(stored(cx).as_ref(), &this.thread);
                // The layout still applies now; only the next start would miss it.
                let _ = live::save_preferences(cx, &[(PREFERENCE, value)]);
            });
        }));
    }

    fn edit(&mut self, change: impl FnOnce(&mut Tabs), cx: &mut Context<Self>) {
        let before = self.tabs.tabs.clone();
        change(&mut self.tabs);
        let held = &self.tabs.tabs;
        let gone = before
            .into_iter()
            .filter(|tab| !held.iter().any(|it| same_tab(it, tab)));
        let gone: Vec<PanelTab> = gone.collect();
        for tab in &gone {
            if let PanelTab::SideChat { thread } = tab {
                delete_unused(thread, cx);
            }
        }
        self.close_pages(&gone, cx);
        self.closed.extend(gone);
        self.changed(cx);
    }

    /// Moves a side chat to the main screen. Its tab goes; the chat is not thrown away.
    fn open_in_main(&mut self, index: usize, thread: &str, cx: &mut Context<Self>) {
        self.tabs.close(index);
        self.changed(cx);
        let environment = self.context.read(cx).environment_id().map(str::to_owned);
        if let Some(environment) = environment {
            crate::shell::navigate(format!("/{environment}/{thread}"), cx);
        }
    }

    /// Tells the title bar and the page whether the panel is open.
    fn publish(&self, cx: &mut Context<Self>) {
        let id = self
            .context
            .read(cx)
            .work_id()
            .unwrap_or_default()
            .to_owned();
        if Layout::panel_open(&id, cx) != self.tabs.open {
            let open = &mut cx.default_global::<Layout>().open_panels;
            if self.tabs.open {
                open.insert(id);
            } else {
                open.remove(&id);
            }
        }
    }

    fn follow_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = cx.try_global::<Layout>() else {
            return;
        };
        let (presses, is_mine) = (
            layout.right_presses,
            self.context.read(cx).work_id() == Some(layout.right_for.as_str()),
        );
        if presses != self.pressed {
            self.pressed = presses;
            if is_mine {
                self.toggle(window, cx);
            }
        }
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(|tabs| tabs.open = !tabs.open, cx);
        if self.tabs.open {
            window.focus(&self.focus, cx);
        }
    }

    fn shortcut(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = ModifierState {
            control: keystroke.modifiers.control,
            alt: keystroke.modifiers.alt,
            shift: keystroke.modifiers.shift,
            platform: keystroke.modifiers.platform,
        };
        let context = ShortcutContext {
            right_panel_open: self.tabs.open,
            ..ShortcutContext::default()
        };
        let keymap = shortcuts::keymap(cx);
        let command = keymap.command_for(
            &keystroke.key,
            modifiers,
            context,
            cfg!(target_os = "macos"),
        );
        match command {
            Some("rightPanel.toggle") => self.toggle(window, cx),
            Some("rightPanel.new") => {
                // Without a tab in front the panel lists what it can open.
                self.edit(|tabs| tabs.active = tabs.tabs.len(), cx);
                window.focus(&self.focus, cx);
            }
            Some("rightPanel.close") if self.tabs.open => {
                self.edit(
                    |tabs| match tabs.current() {
                        Some(_) => tabs.close(tabs.active),
                        None => tabs.open = false,
                    },
                    cx,
                );
            }
            // Two places take the keys here: the panel and the message box.
            Some("workspace.focusNext" | "workspace.focusPrevious") => {
                if self.tabs.open && !self.focus.contains_focused(window, cx) {
                    window.focus(&self.focus, cx);
                } else {
                    self.context.update(cx, |_, cx| {
                        cx.emit(ThreadEvent::Command("composer.focus"));
                    });
                }
            }
            Some(command @ ("preview.toggle" | "threadPanel.toggle")) => {
                let tab = if command == "preview.toggle" {
                    PanelTab::Browser
                } else {
                    PanelTab::Details
                };
                let in_front = self.tabs.current().is_some_and(|current| {
                    *current == tab || (tab == PanelTab::Browser && tabs::is_browser(current))
                });
                if self.tabs.open && in_front {
                    self.edit(|tabs| tabs.open = false, cx);
                } else {
                    self.show(tab, window, cx);
                }
            }
            Some("rightPanel.toggleMaximized") => {
                let maximize = !self.tabs.open || !self.tabs.maximized;
                self.edit(
                    |tabs| {
                        tabs.open = true;
                        tabs.maximized = maximize;
                    },
                    cx,
                );
                if maximize {
                    window.focus(&self.focus, cx);
                }
            }
            Some("view.reopenClosed") => self.reopen(window, cx),
            Some("editor.openFavorite") => {
                if let Some(folder) = shared::folder(self.context.read(cx), cx) {
                    details::open_favorite(&folder.cwd, window, cx);
                }
            }
            Some("diff.toggle") => {
                if self.tabs.open && self.tabs.current() == Some(&PanelTab::Changes) {
                    self.edit(|tabs| tabs.open = false, cx);
                } else {
                    self.show(PanelTab::Changes, window, cx);
                }
            }
            _ => {}
        }
    }

    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while let Some(tab) = self.closed.pop() {
            if let PanelTab::Page { id } = &tab {
                self.reopen_page(id, window, cx);
                return;
            }
            if !self.tabs.tabs.iter().any(|held| same_tab(held, &tab)) {
                self.show(tab, window, cx);
                return;
            }
        }
    }

    fn side_gate(&self, cx: &App) -> Gate {
        gate(self.context.read(cx), may(ORCHESTRATION_OPERATE, cx), cx)
    }

    /// What can be opened, with the key that opens it, in the web app's order.
    fn surfaces(&self, cx: &App) -> Vec<Surface> {
        let side = self.side_gate(cx);
        let started = self.context.read(cx).thread_id().is_some();
        let all = [
            Surface::new(PanelTab::Browser, "B"),
            Surface::new(PanelTab::Terminal, "T"),
            Surface::new(PanelTab::Files, "F"),
            Surface::new(PanelTab::Changes, "D"),
            Surface::new(PanelTab::Related, "L"),
            Surface::new(PanelTab::Device, "M"),
            Surface::new(PanelTab::Servers, ""),
            Surface::new(PanelTab::Details, ""),
            Surface::new(
                PanelTab::SideChat {
                    thread: String::new(),
                },
                "",
            ),
        ];
        all.into_iter()
            .filter(|surface| is_known(&surface.tab, &self.others))
            .filter(|surface| !matches!(surface.tab, PanelTab::SideChat { .. }) || side.offered)
            .map(|mut surface| {
                if surface.tab == PanelTab::Related && !linked::available(&self.context, cx) {
                    surface.off = Some(linked::NONE_AVAILABLE);
                }
                if matches!(surface.tab, PanelTab::SideChat { .. }) && side.reason.is_some() {
                    surface.off = if started {
                        side.reason
                    } else {
                        Some(strings::SIDE_AFTER_FIRST)
                    };
                }
                surface
            })
            .collect()
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) || event.keystroke.modifiers.modified() {
            return;
        }
        let surfaces = self.surfaces(cx);
        let key = event.keystroke.key.as_str();
        if self.tabs.current().is_some() || surfaces.is_empty() {
            return;
        }
        match key {
            "down" => self.chosen = (self.chosen + 1) % surfaces.len(),
            "up" => self.chosen = (self.chosen + surfaces.len() - 1) % surfaces.len(),
            "enter" => {
                if let Some(surface) = surfaces.into_iter().nth(self.chosen) {
                    self.add(surface.tab, window, cx);
                }
            }
            _ => {
                let Some(surface) = surfaces
                    .into_iter()
                    .find(|surface| surface.key.eq_ignore_ascii_case(key))
                else {
                    return;
                };
                self.add(surface.tab, window, cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The view of the tab in front. It is made when the tab is first looked at.
    fn content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyView> {
        let tab = self.tabs.current()?.clone();
        match &tab {
            PanelTab::Changes => {
                if self.changes.is_none() {
                    self.changes = diff::part(&self.context, window, cx);
                }
                self.changes.clone()
            }
            PanelTab::Files => {
                if self.files.is_none() {
                    self.files = files::part(&self.context, window, cx);
                }
                self.files.clone()
            }
            PanelTab::File { path, line } => {
                if let Some((_, view)) = self.open_files.iter().find(|(held, _)| held == path) {
                    return Some(view.clone().into());
                }
                let view = file::open(&self.context, path, *line, window, cx);
                self.open_files.push((path.clone(), view.clone()));
                Some(view.into())
            }
            PanelTab::SideChat { thread } => {
                let held = self.side_chats.iter().find(|(held, _)| held == thread);
                if let Some((_, view)) = held {
                    return Some(view.clone().into());
                }
                let context = self.context.clone();
                let view = cx.new(|cx| SideChat::new(&context, thread, window, cx));
                self.side_chats.push((thread.clone(), view.clone()));
                Some(view.into())
            }
            PanelTab::PullRequest { query, .. } => {
                let held = self.open_requests.iter().find(|(held, _)| held == query);
                if let Some((_, view)) = held {
                    return Some(view.clone().into());
                }
                let route = Route::parse(&format!("/pull-requests?{query}"));
                let target = Target::from_route(&route)?;
                let theme = Theme::installed(cx).clone();
                let context = self.context.clone();
                let view =
                    cx.new(|cx| PullRequestScreen::live(theme, Some(target), cx).beside(&context));
                self.open_requests.push((query.clone(), view.clone()));
                Some(view.into())
            }
            PanelTab::Page { .. } => self.browser().map(Into::into),
            other => self
                .others
                .iter()
                .find(|(held, _)| held == other)
                .map(|(_, view)| view.clone()),
        }
    }

    fn render_tab(&self, index: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs.tabs[index];
        let active = index == self.tabs.active;
        let label = SharedString::from(self.tab_title(tab, cx));
        let path = match tab {
            PanelTab::File { path, .. } => Some(path.clone()),
            _ => None,
        };
        let side = match tab {
            PanelTab::SideChat { thread } => Some(thread.clone()),
            _ => None,
        };
        let panel = cx.entity();
        // The icon of a tab becomes its close button under the pointer.
        let group = SharedString::from(format!("panel-tab-{index}"));
        let last = index + 1 == self.tabs.tabs.len();
        let alone = self.tabs.tabs.len() == 1;
        div()
            .id(("panel-tab", index))
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(active)
            .tab_index(0)
            .flex()
            .flex_none()
            .items_center()
            .gap_0p5()
            .h(px(24.))
            .max_w(px(144.))
            .pl_1p5()
            .pr_2()
            .rounded(theme.sizes.radius_md)
            .text_xs()
            .cursor_pointer()
            .text_color(if active {
                theme.colors.foreground
            } else {
                theme.colors.muted_foreground
            })
            .when(active, |tab| tab.bg(theme.colors.accent))
            .when(!active, |tab| {
                tab.hover(|tab| {
                    tab.bg(theme.colors.accent.opacity(0.6))
                        .text_color(theme.colors.foreground)
                })
            })
            .group(group.clone())
            .focus_visible(|tab| tab.border_1().border_color(theme.colors.ring))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.edit(|tabs| tabs.active = index, cx);
            }))
            .on_aux_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.is_middle_click() {
                    this.edit(|tabs| tabs.close(index), cx);
                }
            }))
            .on_drag(
                DraggedTab {
                    index,
                    title: label.clone(),
                },
                |dragged, _, _, cx| {
                    let (index, title) = (dragged.index, dragged.title.clone());
                    cx.new(|_| DraggedTab { index, title })
                },
            )
            .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                let from = dragged.index;
                this.edit(|tabs| tabs.move_tab(from, index), cx);
            }))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(16.))
                    .child(
                        div()
                            .group_hover(group.clone(), |icon| icon.opacity(0.))
                            .child(tab_icon(tab).size(px(12.))),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .group_hover(group, |close| close.opacity(1.))
                            .child(
                                IconButton::new(format!("close-tab-{index}"), IconName::Close)
                                    .label(strings::CLOSE_TAB.replace("{title}", &label))
                                    .size(ButtonSize::IconMicro)
                                    .variant(ButtonVariant::GhostMuted)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.edit(|tabs| tabs.close(index), cx);
                                    })),
                            ),
                    ),
            )
            .child(div().min_w_0().truncate().child(label))
            .context_menu(move |menu, _, _| {
                let menu = match side.clone() {
                    Some(thread) => {
                        let panel = panel.clone();
                        menu.item(PopupMenuItem::new(strings::OPEN_IN_MAIN).on_click(
                            move |_, _, cx| {
                                panel.update(cx, |this, cx| this.open_in_main(index, &thread, cx));
                            },
                        ))
                    }
                    None => menu,
                };
                let item = |label: &'static str, change: fn(&mut Tabs, usize)| {
                    let panel = panel.clone();
                    PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        panel.update(cx, |this, cx| this.edit(|tabs| change(tabs, index), cx));
                    })
                };
                let menu = match path.clone() {
                    Some(path) => menu
                        .item(
                            PopupMenuItem::new(strings::COPY_PATH).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(path.clone()));
                            }),
                        )
                        .separator(),
                    None => menu,
                };
                menu.item(item(strings::CLOSE, Tabs::close))
                    .item(item(strings::CLOSE_OTHERS, Tabs::close_others).disabled(alone))
                    .item(item(strings::CLOSE_RIGHT, Tabs::close_right).disabled(last))
                    .item(item(strings::CLOSE_ALL, |tabs, _| tabs.close_all()))
            })
            .into_any_element()
    }

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let surfaces = self.surfaces(cx);
        let panel = cx.entity();
        let maximized = self.tabs.maximized;
        let tabs = (0..self.tabs.tabs.len())
            .map(|index| self.render_tab(index, theme, cx))
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .h(theme.sizes.workspace_topbar_height)
            .pl_2()
            .pr_3()
            .child(
                div()
                    .id("panel-tabs")
                    .role(Role::TabList)
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                menu_button("panel-add")
                    .icon(Icon::new(IconName::Plus))
                    .accessibility_label(strings::ADD)
                    .tooltip(strings::ADD)
                    .dropdown_menu(move |menu, _, _| add_menu(menu, &surfaces, &panel)),
            )
            .child(div().flex_1())
            .child(
                tool_button(
                    "panel-maximize",
                    if maximized {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    },
                    if maximized {
                        strings::RESTORE
                    } else {
                        strings::MAXIMIZE
                    },
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.edit(|tabs| tabs.maximized = !tabs.maximized, cx);
                })),
            )
            .child(
                tool_button(
                    "panel-toggle",
                    Icon::new(AssetIcon::PanelRight),
                    shortcuts::hint(strings::TOGGLE, "rightPanel.toggle", cx),
                    true,
                )
                .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
            )
            .into_any_element()
    }

    fn render_empty(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let rows = self
            .surfaces(cx)
            .into_iter()
            .enumerate()
            .map(|(index, surface)| {
                let chosen = index == self.chosen;
                let tab = surface.tab.clone();
                div()
                    .id(("panel-surface", index))
                    .role(Role::Button)
                    .aria_label(title(&surface.tab).to_owned())
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .h(px(32.))
                    .px_2p5()
                    .rounded(theme.sizes.control_radius)
                    .cursor_pointer()
                    .when(chosen, |row| row.bg(theme.colors.accent.opacity(0.6)))
                    .hover(|row| row.bg(theme.colors.accent.opacity(0.6)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add(tab.clone(), window, cx);
                    }))
                    .child(
                        tab_icon(&surface.tab)
                            .size(px(16.))
                            .text_color(theme.colors.muted_foreground),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(title(&surface.tab).to_owned()),
                    )
                    .when(!surface.key.is_empty(), |row| {
                        row.child(Kbd::label(surface.key))
                    })
                    .when_some(surface.off, |row, why| {
                        row.opacity(0.5).child(
                            div()
                                .text_xs()
                                .text_color(theme.colors.muted_foreground)
                                .child(why),
                        )
                    })
            })
            .collect::<Vec<_>>();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_6()
            .pb(theme.sizes.workspace_topbar_height)
            .child(
                div()
                    .w_full()
                    .max_w(px(320.))
                    .py_6()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .text_sm()
                    .child(
                        div()
                            .mb(px(10.))
                            .text_center()
                            .font_weight(FontWeight::MEDIUM)
                            .child(strings::OPEN_A_SURFACE),
                    )
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_edge(&self, width: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("panel-edge")
            .role(Role::Splitter)
            .aria_label(strings::RESIZE)
            .tab_index(0)
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .w(px(4.))
            .cursor_col_resize()
            .border_l_1()
            .border_color(theme.colors.transparent)
            .hover(|edge| edge.border_color(theme.colors.border))
            .focus_visible(|edge| edge.border_color(theme.colors.primary.opacity(0.6)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let step = match event.keystroke.key.as_str() {
                    "left" => RESIZE_STEP,
                    "right" => -RESIZE_STEP,
                    _ => return,
                };
                cx.stop_propagation();
                this.edit(|tabs| tabs.width = width + step, cx);
            }))
            .on_drag(Edge, |_, _, _, cx| cx.new(|_| Edge))
            .into_any_element()
    }
}

struct Surface {
    tab: PanelTab,
    key: &'static str,
    /// Why it cannot be opened yet.
    off: Option<&'static str>,
}

impl Surface {
    fn new(tab: PanelTab, key: &'static str) -> Self {
        Self {
            tab,
            key,
            off: None,
        }
    }
}

fn add_menu(menu: PopupMenu, surfaces: &[Surface], panel: &Entity<PanelView>) -> PopupMenu {
    surfaces.iter().fold(menu, |menu, surface| {
        let (panel, tab) = (panel.clone(), surface.tab.clone());
        menu.item(
            PopupMenuItem::new(title(&surface.tab).to_owned())
                .icon(tab_icon(&surface.tab))
                .disabled(surface.off.is_some())
                .on_click(move |_, window, cx| {
                    panel.update(cx, |this, cx| this.add(tab.clone(), window, cx));
                }),
        )
    })
}

/// Throws a side chat away with its tab. The server keeps one with a run or a message.
fn delete_unused(thread: &str, cx: &mut Context<PanelView>) {
    let shell = Live::get(cx).and_then(Live::shell);
    let is_side = shell.and_then(|shell| {
        let snapshot = shell.snapshot.as_ref()?;
        let row = snapshot.threads.iter().find(|row| row.id() == thread)?;
        Some(row.value()["lineage"]["sideChat"] == true)
    });
    if is_side != Some(true) || !may(ORCHESTRATION_OPERATE, cx) {
        return;
    }
    let command = serde_json::json!({
        "type": "thread.delete",
        "threadId": thread,
        "onlyIfUnused": true,
    });
    dispatch(cx, command, |_, _, _| {});
}

fn stored(cx: &App) -> Option<serde_json::Value> {
    Live::get(cx)?
        .preferences()
        .values()
        .get(PREFERENCE)
        .cloned()
}

fn is_known(tab: &PanelTab, others: &[(PanelTab, AnyView)]) -> bool {
    matches!(
        tab,
        PanelTab::Changes
            | PanelTab::Files
            | PanelTab::File { .. }
            | PanelTab::SideChat { .. }
            | PanelTab::PullRequest { .. }
    ) || others.iter().any(|(held, _)| match tab {
        PanelTab::Page { .. } => *held == PanelTab::Browser,
        tab => same_tab(held, tab),
    })
}

fn tab_icon(tab: &PanelTab) -> Icon {
    Icon::new(match tab {
        PanelTab::Details => AssetIcon::Info,
        PanelTab::Changes => AssetIcon::FileDiff,
        PanelTab::Files => AssetIcon::Files,
        PanelTab::File { .. } => AssetIcon::FileText,
        PanelTab::Terminal => AssetIcon::SquareTerminal,
        PanelTab::Browser | PanelTab::Page { .. } => AssetIcon::Globe,
        PanelTab::Device => AssetIcon::Smartphone,
        PanelTab::Servers => AssetIcon::Server,
        PanelTab::Related => AssetIcon::Link,
        PanelTab::SideChat { .. } => AssetIcon::MessagesSquare,
        PanelTab::PullRequest { .. } => AssetIcon::GitPullRequestArrow,
    })
}

impl Render for PanelView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        if !self.tabs.open {
            // The title bar's button opens it.
            return Empty.into_any_element();
        }
        let window_width = f32::from(window.viewport_size().width);
        let sheet = is_sheet(window);
        let width = if sheet {
            tabs::sheet_width(window_width)
        } else {
            self.tabs.width_in(window_width)
        };
        let maximized = self.tabs.maximized;
        let content = match self.content(window, cx) {
            Some(view) => view.into_any_element(),
            None => self.render_empty(&theme, cx),
        };
        div()
            .id("right-panel")
            .role(Role::Complementary)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, _, cx| {
                let width = f32::from(event.bounds.right() - event.event.position.x);
                this.edit(|tabs| tabs.width = width.max(tabs::MIN_WIDTH), cx);
            }))
            .occlude()
            .flex()
            .flex_col()
            .h_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .map(|panel| {
                if maximized {
                    panel.absolute().inset_0()
                } else if sheet {
                    panel
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(width))
                        .max_w_full()
                        .border_l_1()
                        .border_color(theme.colors.border)
                } else {
                    panel
                        .relative()
                        .flex_none()
                        .w(px(width))
                        // Leaves the chat its own smallest width on a window this wide.
                        .max_w(relative(0.64))
                        .border_l_1()
                        .border_color(theme.colors.border)
                }
            })
            .child(self.render_header(&theme, cx))
            .child(div().flex_1().min_h_0().w_full().child(content))
            .when(!maximized && !sheet, |panel| {
                panel.child(self.render_edge(width, &theme, cx))
            })
            .into_any_element()
    }
}
