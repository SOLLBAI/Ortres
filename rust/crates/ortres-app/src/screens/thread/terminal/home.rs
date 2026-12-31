//! Where the terminals of a thread show: the drawer under the chat, or a tab of the panel.

use gpui_kit::*;

use super::tabs::TerminalTabs;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::Theme;

/// `DEFAULT_THREAD_TERMINAL_HEIGHT`
const HEIGHT: f32 = 280.;
const MIN_HEIGHT: f32 = 180.;
const MAX_HEIGHT_RATIO: f32 = 0.75;

/// The dragged top edge of the drawer. Nothing is drawn under the pointer.
struct Edge;

impl Render for Edge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub struct InPanel {
    tabs: Entity<TerminalTabs>,
    _tabs: Subscription,
}

impl InPanel {
    pub fn new(tabs: Entity<TerminalTabs>, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&tabs, |_, _, cx| cx.notify());
        Self {
            tabs,
            _tabs: changed,
        }
    }
}

impl Render for InPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The panel's tab was picked while the drawer had the terminals: they move here.
        if self.tabs.read(cx).drawer_open {
            cx.defer_in(window, |this, _, cx| {
                this.tabs.update(cx, |tabs, cx| tabs.close_drawer(cx));
            });
            return div().size_full().into_any_element();
        }
        div()
            .size_full()
            .child(self.tabs.clone())
            .into_any_element()
    }
}

pub struct Drawer {
    tabs: Entity<TerminalTabs>,
    height: f32,
    _subscriptions: [Subscription; 2],
}

impl Drawer {
    pub fn new(tabs: Entity<TerminalTabs>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&tabs, |_, _, cx| cx.notify());
        let keys = cx.observe_keystrokes(|this, event, _, cx| this.shortcut(&event.keystroke, cx));
        Self {
            tabs,
            height: HEIGHT,
            _subscriptions: [changed, keys],
        }
    }

    fn shortcut(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let held = keystroke.modifiers;
        let modifiers = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let command = shortcuts::keymap(cx).command_for(
            &keystroke.key,
            modifiers,
            ShortcutContext::default(),
            cfg!(target_os = "macos"),
        );
        if command == Some("terminal.toggle") {
            self.tabs.update(cx, |tabs, cx| {
                if tabs.drawer_open {
                    tabs.close_drawer(cx);
                } else {
                    tabs.open_drawer(cx);
                }
            });
        }
    }
}

impl Render for Drawer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.tabs.read(cx);
        if !tabs.drawer_open {
            return div().flex_none().into_any_element();
        }
        let maximized = tabs.maximized;
        let theme = Theme::installed(cx).clone();
        let viewport = f32::from(window.viewport_size().height);
        let most = (viewport * MAX_HEIGHT_RATIO).floor().max(MIN_HEIGHT);
        let height = if maximized {
            most
        } else {
            self.height.clamp(MIN_HEIGHT, most)
        };
        div()
            .id("terminal-drawer")
            .relative()
            .flex_none()
            .w_full()
            .h(px(height))
            .border_t_1()
            .border_color(theme.colors.border)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, _, cx| {
                this.height = f32::from(event.bounds.bottom() - event.event.position.y);
                cx.notify();
            }))
            .child(self.tabs.clone())
            .child(
                div()
                    .id("terminal-drawer-edge")
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(6.))
                    .cursor_row_resize()
                    .on_drag(Edge, |_, _, _, cx| cx.new(|_| Edge)),
            )
            .into_any_element()
    }
}
