//! The native shell: title bar, activity rail, sidebar frame, navigation and the
//! folder-per-screen registry (F5, #4147).
//!
//! Ported from `apps/web/src/components/AppSidebarLayout.tsx`, `AppMenubar.tsx`,
//! `AppRail.tsx`, `SidebarChrome.tsx` and `mainAppLocation.ts`. `open_app_window`
//! in `lib.rs` opens the one application window with this shell.
//!
//! Colours, radii and type come from `crate::theme::Theme` (F2); controls come
//! from `crate::ui` (F3). The shell keeps only the frame numbers that the web
//! layout itself defines (`shell/layout.rs`: 40px title bar, sidebar widths).
//!
//! Screen folders match each issue's `Where` path under `src/screens/` (and
//! `src/shell/` for the sidebar, palette, notifications and updates overlays).
//! Until a screen is written its folder calls [`render_placeholder`], which
//! opens the web app at the same route in the external browser using the F4
//! base URL.

mod account;
mod kept;
pub mod layout;
#[cfg(test)]
mod leave_tests;
pub mod modal;
pub mod navigator;
pub mod no_projects;
pub mod notifications;
pub mod palette;
pub mod placeholder;
pub mod rail;
pub mod recent;
pub mod registry;
#[cfg(test)]
mod request_tests;
pub mod route;
pub mod screen;
pub mod settings_nav;
pub mod shortcuts;
pub mod sidebar;
pub mod titlebar;
pub mod updates;
pub mod window;
mod window_buttons;

pub use kept::Kept;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{Icon, TitleBar, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::sync::Arc;

use ortres_client::connection::ConnectionStatus;
use serde_json::Value;

use crate::app::own_server::{self, OwnServer, Waiting};
use crate::app::quit_hold;
use crate::live::Live;
use crate::screens::plugins;
use crate::screens::pull_requests::detail::PullRequestScreen;
use crate::screens::pull_requests::list::PullRequestList;
use crate::screens::search::{self, SearchEvent, SearchMode, SearchScreen};
use crate::screens::settings::themes;
use crate::screens::thread::composer::state::kept_place;
use crate::screens::thread::page::{Layout, ThreadEvent, ThreadPage, thread_of};
use crate::screens::thread::{draft_id, voice};
use crate::screens::usage::UsageScreen;
use crate::theme::wordmark::Splash;
use crate::theme::{Theme, wordmark};
use crate::ui::{Button, ButtonSize, ButtonVariant, Empty, IconButton};

pub use kept::{Guarded, Proceed};
use navigator::{Navigator, Step};
use rail::RailCapabilities;
use route::{Route, ThreadRouteTarget, own_window_label};
use shortcuts::{CommandAction, ModifierState as KeyModifiers};
use titlebar::{MenuAction, MenuId, MenuRow};

/// The shell application view. It owns navigation, sidebar state, the active
/// theme and the open title-bar menu; screens render through
/// [`registry::ScreenSpec::render`] and read the theme with [`Shell::theme`].
/// The place of the page on the sheet.
const SHEET: &str = "sheet";

pub struct Shell {
    navigator: Navigator,
    sidebar_open: bool,
    sidebar_width: layout::SidebarWidth,
    open_menu: Option<MenuId>,
    zoom: f32,
    viewport_width: Pixels,
    web_base_url: Option<String>,
    capabilities: RailCapabilities,
    plugins_count: usize,
    is_mac: bool,
    theme: Theme,
    focus_handle: FocusHandle,
    pages: kept::Pages,
    /// The environment and the saved servers the left pages belong to.
    belongs: Option<(String, Vec<String>)>,
    /// The file picker or content search over the page.
    search: Option<(Entity<SearchScreen>, Subscription)>,
    connection: Option<ConnectionStatus>,
    config: Option<Arc<Value>>,
    _live: Subscription,
    bare: Option<no_projects::Bare>,
    /// The sidebar of a recorded first start, for pictures.
    first_start: Option<Entity<sidebar::SidebarView>>,
    _appearance: Subscription,
    _own_server: Subscription,
    splash: Option<Entity<Splash>>,
    _notifications: [Subscription; 2],
    /// Provider updates, at the foot of the sidebar.
    updates: Entity<updates::Updates>,
    account: Entity<account::Account>,
    plugins: Entity<plugins::Plugins>,
    _plugins: Subscription,
    /// The capsule of a recording whose box is off screen, by the box it belongs to.
    voice_indicator: Option<(EntityId, AnyView)>,
    _voice: [Subscription; 2],
    _focus_lost: Subscription,
    /// What had the keyboard at the last draw of the window, and at the one before.
    drawn_focus: [Option<FocusHandle>; 2],
    /// The settings sidebar, made when Settings first opens.
    settings_nav: Option<Entity<settings_nav::SettingsNav>>,
    /// Holds the keyboard inside the sheet.
    sheet_focus: FocusHandle,
    in_sheet: bool,
    /// The page under the sheet, while it is drawn.
    under: Option<Route>,
    /// Threads and new-thread pages in visit order, and the open Ctrl+Tab switcher.
    recent: recent::RecentThreads,
    recent_switcher: Option<recent::Switcher>,
}

/// The shell of the window, for the screens inside it.
/// The shells of the windows, the one that was used last at the end.
#[derive(Default)]
struct OpenShells(Vec<WeakEntity<Shell>>);

impl Global for OpenShells {}

fn bring_forward(shell: WeakEntity<Shell>, cx: &mut App) {
    let shells = &mut cx.default_global::<OpenShells>().0;
    shells.retain(|held| *held != shell && held.upgrade().is_some());
    shells.push(shell);
}

/// Opens the page at `path`, an address of the web app. It happens after the current update, so
/// a screen may call it from its own handlers.
pub fn navigate(path: impl Into<String>, cx: &mut App) {
    let path = path.into();
    cx.defer(move |cx| {
        let shell = open_shell(cx);
        if let Some(shell) = shell {
            shell.update(cx, |shell, cx| shell.navigate_to_path(&path, cx));
        }
    });
}

/// [`navigate`] without a new history entry, as moving between settings sections does.
pub fn replace(path: impl Into<String>, cx: &mut App) {
    let path = path.into();
    cx.defer(move |cx| {
        let shell = open_shell(cx);
        if let Some(shell) = shell {
            shell.update(cx, |shell, cx| {
                shell.go(Step::Replace(Route::parse(&path)), cx);
            });
        }
    });
}

/// Opens the file picker or the content search over the page, after the current update.
pub fn open_search(mode: SearchMode, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let shell = open_shell(cx);
        if let Some(shell) = shell {
            shell.update(cx, |shell, cx| shell.toggle_search(mode, window, cx));
        }
    });
}

/// Starts a thread on the computer that has a folder for threads without a project.
pub fn start_without_project(window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let shell = open_shell(cx);
        if let Some(shell) = shell {
            shell.update(cx, |shell, cx| {
                shell.new_without_project(window, cx);
            });
        }
    });
}

/// Asks the thread on screen for something, after the current update.
pub fn tell_thread(event: ThreadEvent, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |_, cx| {
        let shell = open_shell(cx);
        if let Some(shell) = shell {
            shell.update(cx, |shell, cx| {
                let main = shell.front();
                let at = shell.route().pathname().to_owned();
                search::tell_thread(main, &at, event, cx);
            });
        }
    });
}

/// The window of the app, also while another app is in front.
pub fn window(cx: &App) -> Option<AnyWindowHandle> {
    cx.active_window()
        .or_else(|| cx.windows().into_iter().next())
}

/// Does what an entry of the title bar's menus does, after the current update.
pub fn perform(action: MenuAction, cx: &mut App) {
    cx.defer(move |cx| {
        let shell = open_shell(cx);
        if let (Some(shell), Some(window)) = (shell, window(cx)) {
            let _ = window.update(cx, |_, window, cx| {
                shell.update(cx, |shell, cx| {
                    shell.perform_menu_action(action, window, cx);
                })
            });
        }
    });
}

fn read_bare(cx: &App) -> Option<no_projects::Bare> {
    no_projects::state(&Live::get(cx)?.environments())
}

/// Whether the window's shell shows the home page.
pub fn at_home(cx: &App) -> bool {
    open_shell(cx).is_some_and(|shell| shell.read(cx).route().pathname() == "/")
}

fn open_shell(cx: &App) -> Option<Entity<Shell>> {
    let shells = cx.try_global::<OpenShells>()?;
    shells.0.iter().rev().find_map(WeakEntity::upgrade)
}

/// Whether the window's page holds a draft that closing it would lose.
pub fn has_draft(cx: &App) -> bool {
    open_shell(cx).is_some_and(|shell| {
        let shell = shell.read(cx);
        let guard = shell.pages.guard("main");
        shell.sheet_draft(cx).is_some() || guard.is_some_and(|guard| (guard.unsaved)(cx))
    })
}

/// Has the page with a draft ask whether to drop it, and call `go` on a yes. `false` when
/// there is no draft.
pub fn ask_about_draft(go: Proceed, cx: &mut App) -> bool {
    if !has_draft(cx) {
        return false;
    }
    let Some(shell) = open_shell(cx) else {
        return false;
    };
    shell.update(cx, |shell, cx| {
        if let Some(guard) = shell.sheet_draft(cx) {
            (guard.ask)(go, cx);
            return true;
        }
        let Some(guard) = shell.pages.guard("main") else {
            return false;
        };
        // The question is the page's, so a sheet over it goes first.
        if shell.navigator.route().is_app_modal_page() {
            shell.navigator.close_modal();
            cx.notify();
        }
        (guard.ask)(go, cx);
        true
    })
}

/// Closes the page that lies over another one and goes back to that one.
pub fn close_modal(cx: &mut App) {
    cx.defer(|cx| {
        let shell = open_shell(cx);
        if let Some(shell) = shell {
            shell.update(cx, |shell, cx| shell.close_modal(cx));
        }
    });
}

/// Paints every window with `theme`, after the current update.
pub fn set_theme(theme: Theme, cx: &mut App) {
    cx.defer(move |cx| {
        let shells = cx.try_global::<OpenShells>();
        for shell in shells.map(|shells| shells.0.clone()).unwrap_or_default() {
            let _ = shell.update(cx, |shell, cx| shell.set_theme(theme.clone(), cx));
        }
    });
}

/// Text a printable keystroke types, including the first key an input method hands over.
fn typed_text(event: &KeyDownEvent) -> Option<String> {
    let keys = &event.keystroke;
    if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
        return None;
    }
    if let Some(text) = keys.key_char.as_deref()
        && !text.is_empty()
        && !text.chars().any(char::is_control)
    {
        return Some(text.to_owned());
    }
    if keys.key == "space" {
        return Some(" ".to_owned());
    }
    let mut letters = keys.key.chars();
    let (Some(letter), None) = (letters.next(), letters.next()) else {
        return None;
    };
    if letter.is_control() {
        return None;
    }
    let letter = if keys.modifiers.shift && letter.is_ascii_lowercase() {
        letter.to_ascii_uppercase()
    } else {
        letter
    };
    Some(letter.to_string())
}

impl Shell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this = cx.weak_entity();
        bring_forward(this, cx);
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        crate::screens::welcome::watch(cx);
        let handle = window.window_handle();
        let live = cx.observe_global::<Live>(move |shell, cx| {
            let connection = Live::get(cx).and_then(Live::connection);
            if shell.connection != connection {
                // Clones outlive the client that started them, so their notices start here.
                if matches!(connection, Some(ConnectionStatus::Connected)) {
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, window, cx| {
                            crate::screens::add_project::clones::watch(window, cx);
                        });
                    });
                }
                shell.connection = connection;
                cx.notify();
            }
            // The server may publish the chosen theme.
            let config = Live::get(cx).and_then(Live::server_config);
            let same = match (&shell.config, &config) {
                (Some(old), Some(new)) => old["environmentThemes"] == new["environmentThemes"],
                (old, new) => old.is_none() && new.is_none(),
            };
            shell.config = config;
            let bare = read_bare(cx);
            if shell.bare != bare {
                shell.bare = bare;
                cx.notify();
            }
            shell.follow_environment(cx);
            if !same {
                themes::apply(cx);
            }
        });
        let appearance = cx.observe_window_appearance(window, |_, _, cx| themes::apply(cx));
        let voice_owner = voice::watch(cx, |_, cx| cx.notify());
        let activation = cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                bring_forward(cx.weak_entity(), cx);
            } else {
                voice::blurred(cx);
            }
        });
        let _voice = [voice_owner, activation];
        // Such as the button that stopped the agent: without a place for the keyboard, no
        // shortcut works until the next click.
        let focus_lost = cx.on_focus_lost(window, |shell, window, cx| {
            // A dialog that just opened may take it before it is drawn.
            let now = window.focused(cx);
            if now.is_some() && now != shell.drawn_focus[1] {
                return;
            }
            let focus = if shell.in_sheet {
                &shell.sheet_focus
            } else {
                &shell.focus_handle
            };
            window.focus(focus, cx);
        });
        // The title bar's layout buttons show what is open.
        cx.observe_global::<Layout>(|_, cx| cx.notify()).detach();
        let own_server = cx.observe_global::<OwnServer>(|_, cx| cx.notify());
        let notifications = notifications::attach(window, cx);
        let updates = cx.new(updates::Updates::new);
        let account = cx.new(account::Account::new);
        let plugins = plugins::global(window, cx);
        // The rail counts them.
        let _plugins = cx.observe(&plugins, |_, _, cx| cx.notify());
        Self {
            navigator: Navigator::new(Route::parse("/")),
            sidebar_open: true,
            sidebar_width: layout::SidebarWidth::default(),
            open_menu: None,
            zoom: 1.0,
            viewport_width: px(0.),
            web_base_url: Live::get(cx)
                .and_then(Live::web_base_url)
                .map(str::to_owned),
            capabilities: RailCapabilities::default(),
            plugins_count: 0,
            is_mac: cfg!(target_os = "macos"),
            theme: Theme::light(),
            focus_handle,
            pages: kept::Pages::default(),
            belongs: None,
            search: None,
            connection: Live::get(cx).and_then(Live::connection),
            config: Live::get(cx).and_then(Live::server_config),
            _live: live,
            bare: read_bare(cx),
            first_start: None,
            _appearance: appearance,
            _own_server: own_server,
            splash: None,
            _notifications: notifications,
            updates,
            account,
            plugins,
            _plugins,
            settings_nav: None,
            voice_indicator: None,
            _voice,
            _focus_lost: focus_lost,
            drawn_focus: [None, None],
            sheet_focus: cx.focus_handle(),
            in_sheet: false,
            under: None,
            recent: recent::RecentThreads::default(),
            recent_switcher: None,
        }
    }

    pub fn with_theme(mut self, theme: Theme) -> Self {
        self.theme = theme;
        self
    }

    /// The home page of a first start, for pictures: no project anywhere, on recorded data.
    pub fn recorded_first_start(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = self.theme.clone();
        let sidebar = cx.new(|cx| sidebar::SidebarView::without_projects(theme, window, cx));
        self.first_start = Some(sidebar);
        self.bare = Some(no_projects::Bare {
            scratch: Some(no_projects::Scratch { environment: None }),
        });
        self
    }

    /// `false` when no connected computer offers it.
    fn new_without_project(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let environments = Live::get(cx).map(Live::environments).unwrap_or_default();
        let Some(scratch) = no_projects::scratch(&environments) else {
            return false;
        };
        self.start_without_project(scratch, window, cx);
        true
    }

    /// Connects again and builds every page again. What is typed and the running agents stay.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(live) = Live::get(cx) {
            let environments = live.environments();
            if let Some(data) = live.data() {
                data.retry(None);
                for environment in &environments {
                    data.retry(Some(&environment.id));
                }
            }
        }
        self.open_menu = None;
        self.search = None;
        self.pages.reload(cx);
        window.refresh();
        cx.notify();
    }

    fn start_without_project(
        &mut self,
        scratch: no_projects::Scratch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = window.window_handle();
        let environment = scratch.environment.clone();
        crate::live::run(
            cx,
            move |data| async move {
                let input = serde_json::json!({});
                data.call(environment.as_deref(), "projects.ensureScratch", input)
                    .await
            },
            move |shell, answer, cx| match answer {
                Ok(answer) => {
                    let Some(project) = answer["projectId"].as_str() else {
                        return;
                    };
                    let mut path = format!("/new?project={}", sidebar::encode(project));
                    if let Some(id) = &scratch.environment {
                        path = format!("{path}&environment={}", sidebar::encode(id));
                    }
                    shell.navigate_to_path(&path, cx);
                }
                Err(error) => crate::live::commands::notify_failure(
                    handle,
                    crate::screens::thread::composer::strings::SCRATCH_FAILED,
                    &error,
                    cx,
                ),
            },
        );
    }

    pub fn with_web_base_url(mut self, base: Option<String>) -> Self {
        self.web_base_url = base;
        self
    }

    pub fn with_capabilities(mut self, capabilities: RailCapabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn with_route(mut self, route: Route) -> Self {
        self.remember_visit(&route);
        self.navigator = Navigator::new(route);
        self
    }

    pub fn set_web_base_url(&mut self, base: Option<String>, cx: &mut Context<Self>) {
        self.web_base_url = base;
        cx.notify();
    }

    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        crate::theme::apply_to_gpui_kit(&theme, cx);
        sidebar::set_theme(&theme, cx);
        self.theme = theme;
        self.size_text(cx);
        self.pages.drop_fixed_theme();
        cx.notify();
    }

    /// The sheet and the page under it are drawn in one frame. At one place they would push each
    /// other out every time, and a page that comes back asks the server again.
    fn place(&self, place: &'static str) -> &'static str {
        if place == "main" && self.in_sheet && self.under.is_none() {
            SHEET
        } else {
            place
        }
    }

    /// The page the user sees: the one on the sheet when there is one.
    fn front(&self) -> Option<AnyView> {
        self.pages.shown(if self.in_sheet { SHEET } else { "main" })
    }

    /// The screen shown at `place`. It is built once and kept with its state until `key`
    /// changes there, such as another thread id. A settings page is also built again for
    /// another theme; every other page reads the installed one when it draws.
    pub fn view<V: Render>(
        &mut self,
        place: &'static str,
        key: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> AnyElement {
        let key = key.into();
        let place = self.place(place);
        if let Some(view) = self.pages.find(place, &key, cx) {
            return view.into_any_element();
        }
        let view: AnyView = cx.new(|cx| build(window, cx)).into();
        let settings = self.route().pathname().starts_with("/settings");
        let page = kept::Page::new(key, view.clone()).with_fixed_theme(settings);
        self.pages.show(place, page, cx);
        view.into_any_element()
    }

    /// [`Self::view`] for a main page that is also kept for a while after it was left.
    pub fn kept_view<V: Kept>(
        &mut self,
        key: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> AnyElement {
        let key = key.into();
        let place = self.place("main");
        if let Some(view) = self.pages.find(place, &key, cx) {
            return view.into_any_element();
        }
        let view = cx.new(|cx| build(window, cx));
        self.pages
            .show(place, kept::Page::kept(key, view.clone()), cx);
        view.into_any_element()
    }

    /// Left pages show another environment's data once it changes.
    fn follow_environment(&mut self, cx: &App) {
        let Some(config) = &self.config else {
            return;
        };
        let environment = config["environment"]["environmentId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let saved = Live::get(cx).map(|live| {
            let ids = live.saved().iter().map(|it| it.id.clone());
            ids.collect::<Vec<_>>()
        });
        let belongs = Some((environment, saved.unwrap_or_default()));
        if self.belongs != belongs {
            if self.belongs.is_some() {
                self.pages.forget();
            }
            self.belongs = belongs;
        }
    }

    /// Whether the server answers; `None` without one.
    pub fn connection(&self) -> Option<&ConnectionStatus> {
        self.connection.as_ref()
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn route(&self) -> &Route {
        self.under
            .as_ref()
            .unwrap_or_else(|| self.navigator.route())
    }

    pub fn web_base_url(&self) -> Option<&str> {
        self.web_base_url.as_deref()
    }

    pub fn navigator(&self) -> &Navigator {
        &self.navigator
    }

    pub fn is_sidebar_open(&self) -> bool {
        self.sidebar_open
    }

    pub fn sidebar_width(&self) -> f32 {
        self.sidebar_width.get()
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn open_menu(&self) -> Option<MenuId> {
        self.open_menu
    }

    pub fn plugins_count(&self) -> usize {
        self.plugins_count
    }

    pub fn set_plugins_count(&mut self, count: usize, cx: &mut Context<Self>) {
        self.plugins_count = count;
        cx.notify();
    }

    pub fn navigate_to(&mut self, route: Route, cx: &mut Context<Self>) {
        if crate::screens::welcome::held(cx) {
            return;
        }
        // Only the hosted web app has this page; the others redirect.
        let route = match route.pathname() {
            "/approve-agent" => Route::parse("/"),
            _ => route,
        };
        self.go(Step::Open(route), cx);
    }

    /// The one way the route changes, so that no way goes round a page with a draft.
    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        if self.held_by_draft(&step, cx) {
            return;
        }
        if let Some(route) = self.navigator.step(&step) {
            self.remember_visit(&route);
            self.recent_switcher = None;
            self.open_menu = None;
            settings_nav::lead_to(&route, cx);
            self.open_placeholder_if_needed(&route, cx);
            cx.notify();
        }
    }

    fn remember_visit(&mut self, route: &Route) {
        if let Some(target) = recent::target_of(route) {
            self.recent.visit(target);
        }
    }

    fn recent_entries(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<recent::SwitchEntry> {
        let current = recent::target_of(self.route());
        let theme = self.theme.clone();
        let sidebar = sidebar::shared(&theme, window, cx);
        let sidebar = sidebar.read(cx);
        self.recent.switch_entries(
            current.as_ref(),
            |target| match target {
                recent::RecentTarget::Thread {
                    environment_id,
                    thread_id,
                } => sidebar.has_recent_thread(environment_id, thread_id),
                recent::RecentTarget::New { .. } => true,
            },
            |target| match target {
                recent::RecentTarget::Thread { thread_id, .. } => {
                    sidebar.recent_thread_label(thread_id)
                }
                recent::RecentTarget::New { .. } => "New thread".to_owned(),
            },
        )
    }

    fn press_recent_tab(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(switcher) = &mut self.recent_switcher {
            switcher.step(reverse);
            cx.notify();
            return;
        }
        let entries = self.recent_entries(window, cx);
        if entries.is_empty() {
            return;
        }
        let selected = if reverse { entries.len() - 1 } else { 0 };
        self.recent_switcher = Some(recent::Switcher { entries, selected });
        cx.notify();
    }

    fn finish_recent_switch(&mut self, cx: &mut Context<Self>) {
        let Some(switcher) = self.recent_switcher.take() else {
            return;
        };
        let Some(entry) = switcher.selected() else {
            cx.notify();
            return;
        };
        let route = match &entry.target {
            recent::RecentTarget::Thread {
                environment_id,
                thread_id,
            } => Route::parse(&format!("/{environment_id}/{thread_id}")),
            recent::RecentTarget::New { href } => Route::parse(href),
        };
        self.navigate_to(route, cx);
    }

    fn cancel_recent_switch(&mut self, cx: &mut Context<Self>) {
        if self.recent_switcher.take().is_some() {
            cx.notify();
        }
    }

    /// Whether the page stays, because `step` would lose its draft. The page then asks.
    fn held_by_draft(&mut self, step: &Step, cx: &mut Context<Self>) -> bool {
        // The sheet's own draft goes with it, and its question shows on the sheet.
        if let Some(guard) = self.sheet_draft(cx) {
            let to = self.navigator.clone().step(step);
            if to.is_some_and(|to| to.href() != self.navigator.route().href()) {
                let (shell, step) = (cx.weak_entity(), step.clone());
                let go = move |cx: &mut App| {
                    let _ = shell.update(cx, |shell, cx| shell.go(step, cx));
                };
                (guard.ask)(Box::new(go), cx);
                return true;
            }
        }
        let Some(guard) = self.pages.guard("main") else {
            return false;
        };
        if !(guard.unsaved)(cx) {
            return false;
        }
        let from = self.navigator.route();
        let on_sheet = from.is_app_modal_page();
        let page = match self.navigator.modal_return_href() {
            Some(under) if on_sheet => under,
            _ => from,
        };
        let Some(to) = self.navigator.clone().step(step) else {
            return false;
        };
        // A sheet leaves the page under it as it is.
        if to.href() == page.href() || (to.is_app_modal_page() && !page.is_app_modal_page()) {
            return false;
        }
        let mut step = step.clone();
        if on_sheet {
            // The question is the page's, so the sheet goes first.
            self.navigator.close_modal();
            step = Step::Open(to);
            cx.notify();
        }
        let shell = cx.weak_entity();
        let go = move |cx: &mut App| {
            let _ = shell.update(cx, |shell, cx| shell.go(step, cx));
        };
        (guard.ask)(Box::new(go), cx);
        true
    }

    /// The draft of the page on the sheet, when there is one to lose.
    fn sheet_draft(&self, cx: &App) -> Option<kept::Guard> {
        if !self.navigator.route().is_app_modal_page() {
            return None;
        }
        let guard = self.pages.guard(SHEET)?;
        (guard.unsaved)(cx).then_some(guard)
    }

    /// [`Self::view`] for a page that is asked before it is left.
    pub fn guarded_view<V: Guarded>(
        &mut self,
        place: &'static str,
        key: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
    ) -> AnyElement {
        let key = key.into();
        let place = self.place(place);
        if let Some(view) = self.pages.find(place, &key, cx) {
            return view.into_any_element();
        }
        let view = cx.new(|cx| build(window, cx));
        let page = kept::Page::guarded(key, view.clone(), window.window_handle());
        self.pages.show(place, page, cx);
        view.into_any_element()
    }

    /// Drops the query and the hash of the current route, which may hold a pairing code.
    pub fn forget_query(&mut self) {
        let path = Route::parse(self.route().pathname());
        self.navigator.replace(path);
    }

    pub fn navigate_to_screen(&mut self, screen_id: &str, cx: &mut Context<Self>) {
        // Adding a project is a dialog over the page, as the web app's "New project".
        if screen_id == "U7" {
            self.close_menu(cx);
            let start = crate::screens::add_project::Start::Machine;
            return crate::screens::add_project::request(start, cx);
        }
        let Some(spec) = registry::screen_by_id(screen_id) else {
            return;
        };
        let route = spec.default_route();
        self.navigate_to(route, cx);
    }

    pub fn navigate_to_path(&mut self, path: &str, cx: &mut Context<Self>) {
        let preferred = self.default_new_thread(path, cx);
        self.navigate_to(Route::parse(preferred.as_deref().unwrap_or(path)), cx);
    }

    /// "New thread" from a page without a project follows `defaultThreadEnvironmentId`.
    fn default_new_thread(&self, path: &str, cx: &App) -> Option<String> {
        let route = self.route();
        if path != "/new" || route.has_thread() || route.query("project").is_some() {
            return None;
        }
        // The page opens where the unsent message was written for.
        if window(cx).is_some_and(|window| kept_place(window, cx).is_some()) {
            return None;
        }
        let live = Live::get(cx)?;
        let preferred = live.preferences().values()["defaultThreadEnvironmentId"].as_str()?;
        sidebar::new_thread_path(&live.environments(), preferred)
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.open_menu.is_some() {
            self.open_menu = None;
            cx.notify();
        }
    }

    pub fn toggle_menu(&mut self, menu: MenuId, cx: &mut Context<Self>) {
        self.open_menu = if self.open_menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
        cx.notify();
    }

    pub fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.go(Step::CloseModal, cx);
    }

    pub fn open_web_at_current(&self, cx: &mut App) {
        if let Some(screen) = registry::screen_for_route(self.route())
            && !screen.implemented
        {
            self.open_current_in_browser(cx);
        }
    }

    fn open_current_in_browser(&self, cx: &mut App) {
        let Some(base) = self.web_base_url.as_deref() else {
            return;
        };
        if !placeholder::has_web_base(Some(base)) {
            return;
        }
        let url = placeholder::web_url(base, self.route());
        cx.open_url(&url);
    }

    fn open_placeholder_if_needed(&mut self, route: &Route, cx: &mut App) {
        if route.pathname() == "/" {
            crate::screens::welcome::arrived(cx);
        }
        let Some(screen) = registry::screen_for_route(route) else {
            return;
        };
        if screen.implemented {
            return;
        }
        let Some(base) = self.web_base_url.as_deref() else {
            return;
        };
        if !placeholder::has_web_base(Some(base)) {
            return;
        }
        cx.open_url(&placeholder::web_url(base, route));
    }

    fn shortcut_context(&self, editable_focus: bool) -> shortcuts::ShortcutContext {
        let route = self.route();
        shortcuts::ShortcutContext {
            draft_thread_route: route.pathname().starts_with("/draft/"),
            usage_page_open: route.pathname() == "/usage",
            editable_focus,
            is_desktop: true,
            ..Default::default()
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        voice::key_released(&event.keystroke.key, cx);
    }

    /// A printable key typed while nothing takes text goes into the message box, as the web app
    /// does, including the first key of an input method.
    fn type_into_composer(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(text) = typed_text(event) else {
            return false;
        };
        if window.has_focused_input(cx)
            || self.search.is_some()
            || self.open_menu.is_some()
            || self.in_sheet
            || self.route().is_app_modal_page()
        {
            return false;
        }
        let Some(page) = self
            .front()
            .and_then(|page| page.downcast::<ThreadPage>().ok())
        else {
            return false;
        };
        let context = page.read(cx).context().clone();
        context.update(cx, |_, cx| cx.emit(ThreadEvent::InsertText(text)));
        cx.stop_propagation();
        true
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "tab"
            && event.keystroke.modifiers.control
            && !event.keystroke.modifiers.platform
            && !event.keystroke.modifiers.alt
        {
            self.press_recent_tab(event.keystroke.modifiers.shift, window, cx);
            return;
        }
        if self.route().pathname().starts_with("/settings/")
            && self.settings_shortcut(event, window, cx)
        {
            return;
        }
        if event.keystroke.key == "escape" {
            if self.recent_switcher.is_some() {
                self.cancel_recent_switch(cx);
                return;
            }
            if let Some(owner) = voice::owner(cx).filter(|owner| owner.read(cx).voice.is_busy()) {
                owner.update(cx, |composer, cx| composer.cancel_voice(cx));
                return;
            }
            if self.open_menu.is_some() {
                self.open_menu = None;
                cx.notify();
                return;
            }
            if self.route().is_app_modal_page() {
                self.close_modal(cx);
                return;
            }
        }
        if self.type_into_composer(event, window, cx) {
            return;
        }
        let modifiers = KeyModifiers {
            control: event.keystroke.modifiers.control,
            alt: event.keystroke.modifiers.alt,
            shift: event.keystroke.modifiers.shift,
            platform: event.keystroke.modifiers.platform,
        };
        let keymap = shortcuts::keymap(cx);
        if let Some(command) = keymap.command_for(
            &event.keystroke.key,
            modifiers,
            self.shortcut_context(window.has_focused_input(cx)),
            self.is_mac,
        ) {
            if command == "composer.dictation" {
                // A held key repeats, and a repeat must not end what the press started.
                let taken = event.is_held
                    || voice::pressed(&event.keystroke.key, event.keystroke.modifiers, cx);
                if taken {
                    return;
                }
            }
            match search::mode_of(command) {
                Some(mode) => self.toggle_search(mode, window, cx),
                None if self.run_page_command(command, window, cx) => {}
                None => self.perform_action(shortcuts::command_action(command), window, cx),
            }
        } else if let Some(action) =
            shortcuts::app_action(&event.keystroke.key, modifiers, self.is_mac)
        {
            self.perform_action(action, window, cx);
        }
    }

    /// Hands a command to the part of the window that does it. `false` leaves it to the shell.
    fn run_page_command(
        &mut self,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let main = self.front();
        if command.starts_with("usage.") && command != "usage.open" {
            // A letter typed into a field is not a shortcut.
            let page = main.and_then(|page| page.downcast::<UsageScreen>().ok());
            if let Some(page) = page.filter(|_| !window.has_focused_input(cx)) {
                page.update(cx, |page, cx| page.run_command(command, cx));
            }
            return true;
        }
        if (command == "pullRequest.copyNumber" || command.starts_with("rightPanel."))
            && let Some(page) = main
                .clone()
                .and_then(|page| page.downcast::<PullRequestList>().ok())
        {
            page.update(cx, |page, cx| page.run_command(command, cx));
            return true;
        }
        if command == "pullRequest.copyNumber" {
            if let Some(page) = main
                .clone()
                .and_then(|page| page.downcast::<PullRequestScreen>().ok())
            {
                page.update(cx, |page, cx| page.run_command(command, cx));
            }
            return true;
        }
        match command {
            "chat.newWithoutProject" if self.new_without_project(window, cx) => return true,
            "theme.select" => {
                let route = self.route().clone();
                palette::open(
                    &self.theme,
                    &route,
                    palette::items::Page::Themes,
                    "",
                    window,
                    cx,
                );
                return true;
            }
            "appearance.cycle" => {
                palette::next_look(window, cx);
                return true;
            }
            "themeEditor.toggle" => {
                crate::screens::settings::themes::toggle_editor(window, cx);
                return true;
            }
            _ => {}
        }
        let in_thread = [
            "thread.stop",
            "composer.increaseEffort",
            "composer.decreaseEffort",
            "composer.effort",
            "modelPicker.toggle",
            "composer.dictation",
            "terminal.toggle",
            "terminal.new",
            "terminal.split",
            "terminal.splitVertical",
            // The panel and the branch bar watch the keys themselves.
            "threadPanel.toggle",
            "workspace.focusNext",
            "workspace.focusPrevious",
            "composer.host",
            "composer.cycleHost",
            "composer.branch",
            "composer.workspace",
            "composer.previousWorktree",
        ];
        if let Some(command) = in_thread.into_iter().find(|held| *held == command) {
            if let Some(page) = main.and_then(|page| page.downcast::<ThreadPage>().ok()) {
                let context = page.read(cx).context().clone();
                context.update(cx, |_, cx| cx.emit(ThreadEvent::Command(command)));
            }
            return true;
        }
        if command.starts_with("thread.") {
            let threads = sidebar::shared(&self.theme, window, cx);
            return threads.update(cx, |threads, cx| threads.run_command(command, window, cx));
        }
        false
    }

    fn perform_action(
        &mut self,
        action: CommandAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            CommandAction::OpenScreen(screen_id) => self.navigate_to_screen(screen_id, cx),
            CommandAction::OpenOverlay(screen_id) => {
                if screen_id == "D8" {
                    self.toggle_search(SearchMode::Files, window, cx);
                } else if screen_id == "C12" {
                    Layout::toggle_details(cx);
                } else if screen_id == "C5" {
                    let route = self.route();
                    let is_new = matches!(route.pathname(), "/" | "/new");
                    let thread = thread_of(route).1;
                    if let Some(thread) = thread.or_else(|| draft_id::peek(cx).filter(|_| is_new)) {
                        Layout::press_right_panel(&thread, cx);
                    }
                } else if screen_id == "U7" {
                    self.navigate_to_screen("U7", cx);
                } else if screen_id == palette::SCREEN_ID {
                    self.open_menu = None;
                    let route = self.route().clone();
                    let page = palette::items::Page::Root;
                    palette::open(&self.theme, &route, page, "", window, cx);
                    cx.notify();
                } else {
                    // Panels and overlays share the page they belong to; the web
                    // app opens the same page until that screen is written.
                    self.open_web_overlay(screen_id, cx);
                }
            }
            CommandAction::ToggleSidebar => {
                self.sidebar_open = !self.sidebar_open;
                cx.notify();
            }
            CommandAction::NewThread => self.navigate_to_path("/new", cx),
            CommandAction::Back | CommandAction::Forward if crate::screens::welcome::held(cx) => {}
            CommandAction::Back => self.go(Step::Back, cx),
            CommandAction::Forward => self.go(Step::Forward, cx),
            CommandAction::ZoomIn => self.apply_zoom(1.0, cx),
            CommandAction::ZoomOut => self.apply_zoom(-1.0, cx),
            CommandAction::ZoomReset => self.set_zoom(1.0, cx),
            CommandAction::Reload => self.reload(window, cx),
            CommandAction::CloseWindow => {
                crate::app::quit::close_window(window.window_handle(), cx)
            }
            CommandAction::Noop => {}
        }
    }

    fn toggle_search(&mut self, mode: SearchMode, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.search.take();
        if open.is_some_and(|(screen, _)| screen.read(cx).model().mode == mode) {
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        let main = self.front();
        let path = self.route().pathname().to_owned();
        let screen = search::overlay(self.theme.clone(), mode, main, &path, cx);
        // Without a box to type in, the dialog itself takes the keys.
        let focus = screen.read(cx).focus().clone();
        window.focus(&focus, cx);
        let events = cx.subscribe_in(&screen, window, |shell, _, event, window, cx| {
            shell.search = None;
            window.focus(&shell.focus_handle, cx);
            match event {
                SearchEvent::Open { path, line } => {
                    let main = shell.front();
                    let at = shell.route().pathname().to_owned();
                    search::open_file(main, &at, path.clone(), *line, cx);
                }
                SearchEvent::Back => {
                    let route = shell.route().clone();
                    palette::open_again(&shell.theme, &route, window, cx);
                }
                SearchEvent::Closed => {}
            }
            cx.notify();
        });
        self.search = Some((screen, events));
        cx.notify();
    }

    fn open_web_overlay(&mut self, screen_id: &str, cx: &mut Context<Self>) {
        let Some(screen) = registry::screen_by_id(screen_id) else {
            return;
        };
        if !screen.implemented {
            self.open_current_in_browser(cx);
        }
        cx.notify();
    }

    fn apply_zoom(&mut self, direction: f32, cx: &mut Context<Self>) {
        let next = titlebar::apply_zoom(self.zoom, direction * titlebar::ZOOM_STEP);
        self.set_zoom(next, cx);
    }

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = zoom;
        self.size_text(cx);
        cx.refresh_windows();
    }

    /// The window takes the size of a `rem` from the kit's theme at each frame.
    fn size_text(&self, cx: &mut App) {
        let size = self.theme.typography.interface_size * self.zoom;
        gpui_kit::component::Theme::global_mut(cx).font_size = size;
    }

    fn perform_menu_action(
        &mut self,
        action: MenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            MenuAction::NavigatePath(path) => self.navigate_to_path(path, cx),
            MenuAction::NavigateScreen(screen_id) => self.navigate_to_screen(screen_id, cx),
            MenuAction::OpenOverlay(screen_id) => {
                self.perform_action(CommandAction::OpenOverlay(screen_id), window, cx)
            }
            MenuAction::Command(command) => {
                if !self.run_page_command(command, window, cx) {
                    let action = shortcuts::command_action(command);
                    self.perform_action(action, window, cx)
                }
            }
            MenuAction::Edit(edit) => window.dispatch_action(edit.action(), cx),
            MenuAction::Reload => self.reload(window, cx),
            MenuAction::ZoomIn => self.apply_zoom(1.0, cx),
            MenuAction::ZoomOut => self.apply_zoom(-1.0, cx),
            MenuAction::ActualSize => self.set_zoom(1.0, cx),
            MenuAction::CloseWindow => crate::app::quit::close_window(window.window_handle(), cx),
        }
    }

    fn render_titlebar(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let is_mac = self.is_mac;
        // Keeps the presses on the menus from moving the window, and the focus where Edit needs it.
        let mut nav = h_flex()
            .items_center()
            .gap_0p5()
            .occlude()
            .capture_any_mouse_down(|_, window, _| window.prevent_default());

        for menu in titlebar::MENUS {
            let active = self.open_menu == Some(menu.id);
            let menu_id = menu.id;
            let button = Button::new(format!("menubar-{}", menu.id.label()))
                .label(menu.id.label())
                .variant(if active {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::GhostMuted
                })
                .size(ButtonSize::Menubar)
                .on_click(cx.listener(
                    move |shell: &mut Shell,
                          _: &ClickEvent,
                          _: &mut Window,
                          cx: &mut Context<Shell>| {
                        shell.toggle_menu(menu_id, cx)
                    },
                ));
            let mut wrapper = div().relative().child(button);
            if active {
                wrapper = wrapper.child(self.render_menu_popup(menu, theme, cx));
            }
            nav = nav.child(wrapper);
        }

        let search_label = shortcuts::label("commandPalette.toggle", cx)
            .unwrap_or_else(|| if is_mac { "⌘K" } else { "Ctrl+K" }.to_owned());
        let width = f32::from(self.viewport_width);
        let search_width = if width < 640. {
            192.
        } else if width < 1024. {
            256.
        } else {
            384.
        };
        let muted = theme.colors.muted_foreground;
        let edge = theme.colors.foreground.opacity(0.2);
        let (ring, foreground) = (theme.colors.ring, theme.colors.foreground);
        let search = h_flex()
            .id("titlebar-search")
            .role(Role::Button)
            .aria_label("Search")
            .occlude()
            .items_center()
            .gap_2()
            .h_7()
            .w(px(search_width))
            .px_2()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(edge)
            .bg(theme.colors.popover)
            .text_xs()
            .text_color(muted)
            .cursor_pointer()
            .hover(move |style| style.border_color(ring).text_color(foreground))
            .child(Icon::new(IconName::Search).size_3p5().flex_none())
            .child(div().truncate().child("Search"))
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .px_1()
                    .rounded(theme.sizes.radius_sm)
                    .border_1()
                    .border_color(edge)
                    .text_size(theme.typography.text_3xs)
                    .child(search_label),
            )
            .on_click(cx.listener(
                |shell: &mut Shell,
                 _: &ClickEvent,
                 window: &mut Window,
                 cx: &mut Context<Shell>| {
                    shell.perform_action(CommandAction::OpenOverlay("U5"), window, cx)
                },
            ));

        let buttons = self.layout_buttons(cx);
        let menus = h_flex()
            .items_center()
            .h_full()
            .gap_2()
            .child(wordmark::mark().size_7().flex_none())
            .child(nav);
        let bar = self.window_bar(theme, Some(menus), buttons);
        div()
            .relative()
            .flex_shrink_0()
            .w_full()
            .text_size(rems(1.))
            .child(bar)
            // Over the bar, so that it stands in the middle of the window.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(search),
            )
            .into_any_element()
    }

    /// Whether the page is a chat, sent or new. The page without a project has none.
    fn shows_chat(&self) -> bool {
        let route = self.route();
        route.is_chat() && !(self.bare.is_some() && no_projects::is_home(route))
    }

    /// The thread of the chat shown. New thread has its id already, so its panels and terminals
    /// work before it is sent.
    fn chat_thread(&self, cx: &App) -> Option<String> {
        if !self.shows_chat() {
            return None;
        }
        thread_of(self.route()).1.or_else(|| draft_id::peek(cx))
    }

    /// `PanelLayoutControls`: the thread details, the terminal drawer and the right panel,
    /// before the window's own buttons. Only a chat has them.
    fn layout_buttons(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.shows_chat() {
            return None;
        }
        let thread = self.chat_thread(cx);
        let details_on = Layout::details_shown(cx);
        let panel_on = thread
            .as_deref()
            .is_some_and(|thread| Layout::panel_open(thread, cx));
        let button = |id: &'static str, icon: IconName, name: &'static str, on: bool| {
            IconButton::new(id, icon)
                .label(name)
                .tooltip(name)
                .size(ButtonSize::IconSm)
                .variant(if on {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::GhostMuted
                })
        };
        let details = button(
            "titlebar-details",
            IconName::SquareMenu,
            "Toggle thread details panel",
            details_on,
        )
        .on_click(cx.listener(|_, _, _, cx| {
            Layout::toggle_details(cx);
            cx.notify();
        }));
        let drawer_on = thread
            .as_deref()
            .is_some_and(|thread| Layout::drawer_open(thread, cx));
        let is_new = thread.is_none();
        let terminal = button(
            "titlebar-terminal",
            IconName::PanelBottom,
            "Toggle terminal drawer",
            drawer_on,
        )
        .disabled(is_new)
        .on_click(cx.listener(|this, _, window, cx| {
            this.run_page_command("terminal.toggle", window, cx);
            cx.notify();
        }));
        let panel = button(
            "titlebar-panel",
            IconName::PanelRight,
            "Toggle right panel",
            panel_on,
        )
        .disabled(is_new)
        .on_click(cx.listener(move |_, _, _, cx| {
            if let Some(thread) = &thread {
                Layout::press_right_panel(thread, cx);
                cx.notify();
            }
        }));
        let cluster = div().ml_auto().flex().items_center().gap_1().mr_2();
        Some(
            cluster
                .occlude()
                .child(details)
                .child(terminal)
                .child(panel),
        )
    }

    /// The window's own title bar: it moves the window, and on Windows and Linux holds its
    /// buttons.
    fn window_bar(&self, theme: &Theme, start: Option<Div>, end: Option<Div>) -> TitleBar {
        let end = h_flex()
            .h_full()
            .ml_auto()
            .children(end)
            .when(window_buttons::OWN, |this| {
                this.child(window_buttons::WindowButtons)
            });
        TitleBar::new()
            // The kit's own button on Linux would close past the question.
            .on_close_window(|_, window, cx| {
                crate::app::quit::close_window(window.window_handle(), cx)
            })
            .children(start)
            .child(end)
            .window_controls(!window_buttons::OWN)
            .h(px(layout::TITLEBAR_HEIGHT))
            // Room for the traffic lights of macOS.
            .pl(px(if cfg!(target_os = "macos") { 80. } else { 8. }))
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
    }

    fn render_menu_popup(
        &mut self,
        menu: &'static titlebar::MenuSpec,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_thread = self.chat_thread(cx).is_some();
        let is_mac = self.is_mac;
        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, row) in menu.rows.iter().enumerate() {
            match row {
                MenuRow::Separator => {
                    rows.push(
                        div()
                            .h(px(1.))
                            .my_1()
                            .bg(theme.colors.border)
                            .into_any_element(),
                    );
                }
                MenuRow::Item(item) => {
                    let disabled = item.requires_thread && !has_thread;
                    let shortcut = match (item.command, item.chord) {
                        (Some(command), _) => shortcuts::label(command, cx).unwrap_or_default(),
                        (None, Some(chord)) => shortcuts::KeyChord::parse(chord)
                            .map(|parsed| parsed.display(is_mac))
                            .unwrap_or_else(|| chord.to_string()),
                        (None, None) => String::new(),
                    };
                    let action = item.action;
                    let row_id = format!("menu-{}-row-{index}", menu.id.label());
                    let button = Button::new(row_id)
                        .label(item.label)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .disabled(disabled)
                        .on_click(cx.listener(
                            move |shell: &mut Shell,
                                  _: &ClickEvent,
                                  window: &mut Window,
                                  cx: &mut Context<Shell>| {
                                shell.open_menu = None;
                                shell.perform_menu_action(action, window, cx);
                                cx.notify();
                            },
                        ));
                    rows.push(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(button)
                            .child(
                                div()
                                    .text_color(theme.colors.muted_foreground)
                                    .text_size(theme.typography.text_2xs)
                                    .child(shortcut),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let popup = v_flex()
            .absolute()
            .top(px(layout::TITLEBAR_CONTROL_SIZE + 2.0))
            .left(px(0.))
            .w(rems(14.))
            .p_1()
            .gap_1()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .occlude()
            .capture_any_mouse_down(|_, window, _| window.prevent_default())
            .on_mouse_down_out(cx.listener(|shell, event: &MouseDownEvent, _, cx| {
                // The menus' own buttons close and switch.
                if event.position.y > px(layout::TITLEBAR_HEIGHT) {
                    shell.open_menu = None;
                    cx.notify();
                }
            }))
            .children(rows);
        // The page is drawn after the title bar and would cover it.
        deferred(popup).with_priority(1).into_any_element()
    }

    /// Opens the plugin manager; its badge counts the plugins that run.
    fn render_plugins_button(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let count = self.plugins.read(cx).active_count();
        let icon = Icon::new(IconName::Puzzle)
            .size(rail::ICON_SIZE)
            .text_color(theme.colors.sidebar_muted_foreground);
        let button = IconButton::new("rail-plugins", icon)
            .own_icon_size()
            .label(plugins::PLUGINS)
            .tooltip(plugins::PLUGINS)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Icon)
            .on_click(|_, window, cx| plugins::open(window, cx));
        h_flex()
            .w_full()
            .justify_center()
            .child(div().relative().child(button).when(count > 0, |holder| {
                holder.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .min_w_4()
                        .h_4()
                        .px_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme.colors.primary)
                        .text_color(theme.colors.primary_foreground)
                        .text_size(theme.typography.text_3xs)
                        .child(count.to_string()),
                )
            }))
            .into_any_element()
    }

    fn render_rail(&mut self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let route = self.route().clone();
        let capabilities = self.capabilities;
        let mut top: Vec<AnyElement> = Vec::new();
        for item in rail::visible_items(capabilities, rail::RailSlot::Top) {
            let active = rail::is_active(item.id, &route);
            let label = rail::label_for(item, capabilities);
            let screen = item.screen;
            let button =
                IconButton::new(format!("rail-{}", item.id), rail_icon(theme, item, active))
                    .own_icon_size()
                    .label(label)
                    .tooltip(label)
                    .variant(if active {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(ButtonSize::Icon)
                    .on_click(cx.listener(
                        move |shell: &mut Shell,
                              _: &ClickEvent,
                              _: &mut Window,
                              cx: &mut Context<Shell>| {
                            if let Some(screen) = screen {
                                shell.navigate_to_screen(screen, cx);
                            }
                        },
                    ));
            top.push(
                h_flex()
                    .w_full()
                    .justify_center()
                    .child(button)
                    .into_any_element(),
            );
        }

        let mut bottom: Vec<AnyElement> = Vec::new();
        for item in rail::visible_items(capabilities, rail::RailSlot::Bottom) {
            let active = rail::is_active(item.id, &route);
            let label = rail::label_for(item, capabilities);
            let screen = item.screen;
            // The account draws itself, with its picture. The plugins stand above it.
            if item.id == "account" {
                bottom.push(self.render_plugins_button(theme, cx));
                bottom.push(self.account.clone().into_any_element());
                continue;
            }
            let button =
                IconButton::new(format!("rail-{}", item.id), rail_icon(theme, item, active))
                    .own_icon_size()
                    .label(label)
                    .tooltip(label)
                    .variant(if active {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(ButtonSize::Icon)
                    .disabled(screen.is_none())
                    .on_click(cx.listener(
                        move |shell: &mut Shell,
                              _: &ClickEvent,
                              _: &mut Window,
                              cx: &mut Context<Shell>| {
                            if let Some(screen) = screen {
                                shell.navigate_to_screen(screen, cx);
                            }
                        },
                    ));
            bottom.push(
                h_flex()
                    .w_full()
                    .justify_center()
                    .child(button)
                    .into_any_element(),
            );
        }

        v_flex()
            .w(theme.sizes.app_rail_width)
            .h_full()
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .py_2()
            .border_r_1()
            .border_color(theme.colors.sidebar_border)
            .bg(theme.colors.sidebar)
            .child(v_flex().w_full().gap_1p5().children(top))
            .child(div().flex_1())
            .child(v_flex().w_full().gap_1p5().children(bottom))
            .into_any_element()
    }

    /// `/` and the find shortcut open the settings search.
    fn settings_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let keys = &event.keystroke.modifiers;
        let command = keys.control || keys.platform;
        let find = event.keystroke.key == "f" && command && !keys.alt && !keys.shift;
        let slash =
            event.keystroke.key == "/" && !command && !keys.alt && !window.has_focused_input(cx);
        let Some(nav) = self.settings_nav.clone().filter(|_| find || slash) else {
            return false;
        };
        window.prevent_default();
        nav.update(cx, |nav, cx| nav.focus_search(window, cx));
        true
    }

    /// Screens read the environment of the thread or project shown, and otherwise the app's own.
    fn focus_environment(&self, cx: &App) {
        let Some(live) = Live::get(cx) else {
            return;
        };
        // A sheet shows the own server's settings, whatever lies under it.
        let route = Some(self.route()).filter(|route| !route.is_app_modal_page());
        let thread = route.and_then(Route::thread_target);
        let named = match thread {
            Some(ThreadRouteTarget::Server { environment_id, .. }) => Some(environment_id),
            _ => route.and_then(|route| route.query("environment")),
        };
        live.focus(named.as_deref());
    }

    /// The modal route on its sheet.
    fn render_sheet(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let route = self.route().clone();
        let page = match registry::screen_for_route(&route) {
            Some(spec) => (spec.render)(self, window, cx),
            None => self.render_not_found(theme, cx),
        };
        let pathname = route.pathname();
        let (label, content) = if let Some(label) = own_window_label(&route) {
            (label, page)
        } else {
            let nav = self.settings_nav.clone().unwrap_or_else(|| {
                let nav = cx.new(|cx| settings_nav::SettingsNav::new(theme.clone(), window, cx));
                self.settings_nav = Some(nav.clone());
                nav
            });
            let config = self.config.clone();
            nav.update(cx, |nav, _| nav.show(theme, pathname, config));
            let body = settings_nav::body(theme, nav, pathname, page, window, cx);
            (settings_nav::strings::SETTINGS, body)
        };
        modal::frame(theme, label, content, &self.sheet_focus, window)
    }

    fn render_sidebar(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let threads = match &self.first_start {
            Some(recorded) => recorded.clone(),
            None => sidebar::shared(theme, window, cx),
        };
        let has_projects = threads.read(cx).has_projects();
        // Behind Settings and the like, the thread underneath stays the open one.
        let behind = self.navigator.modal_return_thread_target().cloned();
        let open = match self.route().thread_target().or(behind) {
            Some(ThreadRouteTarget::Server { thread_id, .. }) => Some(thread_id),
            _ => None,
        };
        threads.update(cx, |threads, cx| {
            threads.set_open_thread(open.as_deref(), cx);
        });
        let can_back = self.navigator.can_go_back();
        let can_forward = self.navigator.can_go_forward();
        let new_thread = Button::new("sidebar-new-thread")
            .icon(IconName::SquarePen)
            .label("New thread")
            .variant(ButtonVariant::Secondary)
            .size(ButtonSize::Compact)
            .disabled(!has_projects)
            .on_click(cx.listener(
                |shell: &mut Shell, _: &ClickEvent, _: &mut Window, cx: &mut Context<Shell>| {
                    shell.navigate_to_path("/new", cx)
                },
            ));
        let new_project = Button::new("sidebar-new-project")
            .icon(
                Icon::new(IconName::FolderPlus).text_color(theme.colors.contrast_muted_foreground),
            )
            .label("New project")
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Compact)
            .on_click(cx.listener(
                |shell: &mut Shell, _: &ClickEvent, _: &mut Window, cx: &mut Context<Shell>| {
                    shell.navigate_to_screen("U7", cx)
                },
            ));
        let arrow = |icon: IconName| Icon::new(icon).size_3p5();
        let back = IconButton::new("sidebar-back", arrow(IconName::ArrowLeft))
            .label("Go back")
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .tooltip("Go back")
            .disabled(!can_back)
            .on_click(cx.listener(
                |shell: &mut Shell,
                 _: &ClickEvent,
                 window: &mut Window,
                 cx: &mut Context<Shell>| {
                    if shell.navigator.can_go_back() {
                        shell.perform_action(CommandAction::Back, window, cx);
                    }
                },
            ));
        let forward = IconButton::new("sidebar-forward", arrow(IconName::ArrowRight))
            .label("Go forward")
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .tooltip("Go forward")
            .disabled(!can_forward)
            .on_click(cx.listener(
                |shell: &mut Shell,
                 _: &ClickEvent,
                 window: &mut Window,
                 cx: &mut Context<Shell>| {
                    if shell.navigator.can_go_forward() {
                        shell.perform_action(CommandAction::Forward, window, cx);
                    }
                },
            ));

        let toggle = IconButton::new("sidebar-toggle", IconName::PanelLeftClose)
            .label("Toggle main sidebar")
            .tooltip("Toggle main sidebar")
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .on_click(
                cx.listener(|shell: &mut Shell, _: &ClickEvent, window, cx| {
                    shell.perform_action(CommandAction::ToggleSidebar, window, cx);
                }),
            );

        v_flex()
            .w(px(self.sidebar_width.get()))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(theme.colors.sidebar_border)
            .bg(theme.colors.sidebar)
            .text_color(theme.colors.sidebar_foreground)
            .child(
                v_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .pr_3()
                    .pb_1()
                    .child(
                        h_flex()
                            .items_center()
                            .pl(px(13.))
                            .h(px(if cfg!(target_os = "macos") {
                                52.
                            } else {
                                layout::TITLEBAR_HEIGHT
                            }))
                            .child(div().mr(px(9.)).child(toggle))
                            .child(
                                h_flex()
                                    .id("sidebar-brand")
                                    .role(Role::Link)
                                    .aria_label("Ortres home")
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        h_flex()
                                            .id("sidebar-home")
                                            .gap_2()
                                            .h_8()
                                            .cursor_pointer()
                                            .on_click(cx.listener(
                                                |shell: &mut Shell, _: &ClickEvent, _, cx| {
                                                    shell.navigate_to_path("/", cx)
                                                },
                                            ))
                                            .child(wordmark::mark().size_6().flex_none())
                                            .child(wordmark::small_wordmark(cx).flex_none()),
                                    ),
                            )
                            .child(h_flex().child(back).child(forward)),
                    )
                    .child(v_flex().px_2().gap_1().child(new_thread).child(new_project)),
            )
            .child(div().flex_1().min_h_0().w_full().child(threads))
            .child(self.updates.clone())
            .into_any_element()
    }

    pub fn render_placeholder_view(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let route = self.route().clone();
        let screen = registry::screen_for_route(&route);
        let title = screen
            .map(|screen| screen.title)
            .unwrap_or("Page not found");
        let is_modal = route.is_app_modal_page();
        let mut actions = h_flex().gap_2();
        actions = actions.child(
            Button::new("placeholder-open")
                .label("Open")
                .variant(ButtonVariant::Default)
                .size(ButtonSize::Sm)
                .tooltip("Open in the web app")
                .on_click(cx.listener(
                    |shell: &mut Shell, _: &ClickEvent, _: &mut Window, cx: &mut Context<Shell>| {
                        shell.open_web_at_current(cx)
                    },
                )),
        );
        if is_modal {
            actions = actions.child(
                Button::new("modal-close")
                    .label("Close")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(
                        |shell: &mut Shell,
                         _: &ClickEvent,
                         _: &mut Window,
                         cx: &mut Context<Shell>| { shell.close_modal(cx) },
                    )),
            );
        }
        if screen.is_none() {
            actions = actions.child(
                Button::new("not-found-home")
                    .label("Go home")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(
                        |shell: &mut Shell,
                         _: &ClickEvent,
                         _: &mut Window,
                         cx: &mut Context<Shell>| {
                            shell.navigate_to_path("/", cx)
                        },
                    )),
            );
        }
        let theme = self.theme.clone();
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .child(
                Empty::new("screen-placeholder")
                    .title(title)
                    .description(route.href())
                    .action(actions),
            )
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .into_any_element()
    }

    fn render_not_found(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(
                Empty::new("not-found").title("Page not found").action(
                    Button::new("not-found-home")
                        .label("Go home")
                        .variant(ButtonVariant::Default)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(
                            |shell: &mut Shell,
                             _: &ClickEvent,
                             _: &mut Window,
                             cx: &mut Context<Shell>| {
                                shell.navigate_to_path("/", cx)
                            },
                        )),
                ),
            )
            .into_any_element()
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Whether a dialog of the library lies over the shell, under its own shade. A window without the
/// library's root has none, and asking would panic.
fn has_library_dialog(window: &mut Window, cx: &mut App) -> bool {
    let root = window.root::<gpui_kit::component::Root>().flatten();
    root.is_some() && window.has_active_dialog(cx)
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let route = self.route().clone();
        let shell_less = route.is_shell_less();
        self.focus_environment(cx);
        let shown = thread_of(&route).1;
        crate::screens::thread::announce::write_window_title(shown.as_deref(), window, cx);
        self.drawn_focus = [window.focused(cx), self.drawn_focus[0].take()];
        let on_sheet = route.is_app_modal_page();
        if on_sheet != self.in_sheet {
            self.in_sheet = on_sheet;
            if !on_sheet {
                self.pages.close(SHEET, cx);
            }
            // The keyboard goes onto the sheet, and back off it when it closes.
            let focus = if on_sheet {
                self.sheet_focus.clone()
            } else {
                self.focus_handle.clone()
            };
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        self.viewport_width = window.viewport_size().width;
        let waiting = own_server::waiting(cx);
        let starting = matches!(&waiting, Some(Waiting::Starting));
        if !starting {
            self.splash = None;
        }
        let recovery = waiting
            .is_none()
            .then(|| crate::screens::welcome::recovery(&theme, cx))
            .flatten();
        let shell_less = shell_less && waiting.is_none();
        let (content, sheet) = if let Some(waiting) = waiting {
            let content = match waiting {
                Waiting::Starting => self
                    .splash
                    .get_or_insert_with(|| cx.new(Splash::new))
                    .clone()
                    .into_any_element(),
                Waiting::Failed(reason) => render_start_failure(reason, &theme),
            };
            (content, None)
        } else if shell_less {
            let page = match registry::screen_for_route(&route) {
                Some(spec) => (spec.render)(self, window, cx),
                None => self.render_placeholder_view(window, cx),
            };
            (page, None)
        } else {
            let show_rail_sidebar = true;
            let show_sidebar = self.sidebar_open;
            let rail = show_rail_sidebar.then(|| self.render_rail(&theme, cx));
            // Under the sheet, the page that opened it is drawn as if it were still there.
            self.under = on_sheet.then(|| {
                let opener = self.navigator.modal_return_href().cloned();
                opener.unwrap_or_else(|| Route::parse("/"))
            });
            let shown = self.route().clone();
            let show_thread_sidebar = show_sidebar && shown.shows_thread_sidebar();
            let sidebar = show_thread_sidebar.then(|| self.render_sidebar(&theme, window, cx));
            let main = match registry::screen_for_route(&shown) {
                // The home screen has nothing to work with while no computer is connected.
                _ if shown.pathname() == "/" && own_server::is_off_and_alone(cx) => {
                    render_off(&theme)
                }
                _ if self.bare.is_some() && no_projects::is_home(&shown) => {
                    match self.bare.clone() {
                        Some(bare) => no_projects::draw(&theme, &bare, cx),
                        None => self.render_not_found(&theme, cx),
                    }
                }
                Some(spec) => (spec.render)(self, window, cx),
                None => self.render_not_found(&theme, cx),
            };
            self.under = None;
            let mut body = h_flex().items_stretch().flex_1().min_h_0().w_full();
            if let Some(rail) = rail {
                body = body.child(rail);
            }
            if let Some(sidebar) = sidebar {
                body = body.child(sidebar);
            }
            let body = body.child(v_flex().flex_1().min_w_0().min_h_0().w_full().child(main));
            let sheet = on_sheet.then(|| self.render_sheet(&theme, window, cx));
            (body.into_any_element(), sheet)
        };

        let root = v_flex()
            .relative()
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(rems(1.))
            .id("shell-root")
            .relative()
            .track_focus(&self.focus_handle)
            .capture_key_down(quit_hold::key_down)
            .capture_key_up(quit_hold::key_up)
            .on_modifiers_changed(quit_hold::modifiers_changed)
            .on_key_down(cx.listener(Self::on_key_down))
            // Before the field with the keyboard, which may keep the release to itself.
            .capture_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(|shell, event: &ModifiersChangedEvent, _, cx| {
                voice::modifiers_changed(event.modifiers, cx);
                if !event.modifiers.control && shell.recent_switcher.is_some() {
                    shell.finish_recent_switch(cx);
                }
            }));
        if let Some(recovery) = recovery {
            return root
                .child(self.window_bar(&theme, None, None))
                .child(recovery);
        }
        let search = self
            .search
            .as_ref()
            .map(|(screen, _)| div().absolute().inset_0().child(screen.clone()));
        let root = if starting {
            root.child(self.window_bar(&theme, None, None))
                .child(content)
        } else if shell_less {
            root.child(self.window_bar(&theme, None, None))
                .child(div().flex_1().min_h_0().w_full().child(content))
        } else {
            root.child(self.render_titlebar(&theme, cx))
                .child(content)
                .children(sheet)
                .children(search)
        };
        // Drawn after the page, which says whether it shows the recording itself.
        voice::cover(on_sheet, cx);
        let indicator = voice::owner(cx).map(|owner| {
            let id = owner.entity_id();
            match &self.voice_indicator {
                Some((held, view)) if *held == id => view.clone(),
                _ => {
                    let view = voice::indicator(owner, cx);
                    self.voice_indicator = Some((id, view.clone()));
                    view
                }
            }
        });
        if indicator.is_none() {
            self.voice_indicator = None;
        }
        root.children(indicator)
            .children(self.render_recent_switcher(&theme))
            .children(themes::overlay(cx))
            .children(quit_hold::overlay(&theme, cx))
            .when(has_library_dialog(window, cx), |root| {
                let clear = gpui_kit::transparent_black();
                root.child(crate::ui::behind::veil("dialog", clear, Size::default()))
            })
    }
}

impl Shell {
    fn render_recent_switcher(&self, theme: &Theme) -> Option<AnyElement> {
        let switcher = self.recent_switcher.as_ref()?;
        let entries = switcher.entries.iter().enumerate().map(|(index, entry)| {
            let selected = index == switcher.selected;
            h_flex()
                .px_3()
                .py_1p5()
                .gap_2()
                .rounded(px(6.))
                .when(selected, |row| {
                    row.bg(theme.colors.accent)
                        .text_color(theme.colors.accent_foreground)
                })
                .child(entry.label.clone())
        });
        Some(
            div()
                .absolute()
                .top(px(48.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    v_flex()
                        .id("recent-switcher")
                        .w(px(320.))
                        .max_h(px(360.))
                        .overflow_hidden()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.popover)
                        .text_color(theme.colors.popover_foreground)
                        .p_1()
                        .gap_0p5()
                        .children(entries),
                )
                .into_any_element(),
        )
    }
}

/// A rail destination's icon, muted until it is the page shown.
fn rail_icon(theme: &Theme, item: &rail::RailItem, active: bool) -> Icon {
    let colors = &theme.colors;
    Icon::new(item.icon)
        .size(rail::ICON_SIZE)
        .text_color(if active {
            colors.sidebar_foreground
        } else {
            colors.sidebar_muted_foreground
        })
}

/// Placeholder screen entry point: every unwritten screen folder calls this.
pub fn render_placeholder(
    shell: &mut Shell,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> AnyElement {
    shell.render_placeholder_view(window, cx)
}

/// The app's own server could not start.
fn render_start_failure(reason: SharedString, theme: &Theme) -> AnyElement {
    let content = Empty::new("own-server")
        .title(own_server::FAILED)
        .description(reason)
        .action(
            Button::new("own-server-retry")
                .label(own_server::RETRY)
                .size(ButtonSize::Sm)
                .on_click(|_, _, cx| own_server::retry(cx)),
        );
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_center()
        .justify_center()
        .bg(theme.colors.background)
        .child(content)
        .into_any_element()
}

/// The user turned this computer's server off and has no other one.
fn render_off(theme: &Theme) -> AnyElement {
    let empty = Empty::new("own-server-off")
        .title(own_server::OFF_TITLE)
        .description(own_server::OFF_NOTE)
        .action(
            Button::new("own-server-off-open")
                .label(own_server::OFF_ACTION)
                .size(ButtonSize::Sm)
                .on_click(|_, _, cx| navigate("/settings/connections", cx)),
        );
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .items_center()
        .justify_center()
        .bg(theme.colors.background)
        .child(empty)
        .into_any_element()
}

/// Open the single application window with the shell in the chosen theme.
/// Applies the shell's `Theme` to GPUI Kit so the `crate::ui` controls in the
/// title bar, rail and sidebar share the same tokens as the screens.
pub fn open_shell_window(cx: &mut App) -> Task<Result<(AnyWindowHandle, Entity<Shell>)>> {
    open_shell_window_at(cx, "/")
}

/// Opens a shell window showing `route`; a popped-out thread opens its side panel.
pub fn open_shell_window_at(
    cx: &mut App,
    route: &str,
) -> Task<Result<(AnyWindowHandle, Entity<Shell>)>> {
    let theme = themes::Library::read(cx).theme().with_installed_fonts(cx);
    let options = window::options(cx);
    let route = route.to_owned();
    if let Some(route::ThreadRouteTarget::Server { thread_id, .. }) =
        Route::parse(&route).thread_target()
    {
        cx.default_global::<Layout>()
            .opening_panels
            .insert(thread_id);
    }
    gpui_kit::open_window(options, cx, move |window, cx| {
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let shell_theme = theme.clone();
        window.set_window_title("Ortres");
        cx.new(move |cx| {
            window::watch(window, cx);
            let mut shell = Shell::new(window, cx).with_theme(shell_theme);
            if route != "/" {
                shell.navigate_to_path(&route, cx);
            }
            shell
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn shell_layout_keeps_forty_pixel_titlebar_and_rail_width() {
        assert_eq!(layout::TITLEBAR_HEIGHT, 40.0);
        assert_eq!(layout::RAIL_WIDTH, 56.0);
        let theme = Theme::light();
        assert_eq!(theme.sizes.app_rail_width, px(layout::RAIL_WIDTH));
        assert_eq!(
            theme.sizes.titlebar_control_size,
            px(layout::TITLEBAR_CONTROL_SIZE)
        );
    }

    #[test]
    fn every_planned_route_has_a_registered_folder() {
        for id in ["C1", "C3", "D8", "P9", "P10", "T8", "U5", "U6", "U8", "U9"] {
            let spec = registry::screen_by_id(id).unwrap();
            assert!(!spec.slug.is_empty());
            assert!(!spec.route.is_empty());
        }
    }
}
