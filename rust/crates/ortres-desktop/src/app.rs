//! The egui window over [`WindowShell`]: title bar, sidebar, content and right panel.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui::{
    self, Align, CentralPanel, FontData, FontDefinitions, FontFamily, Frame, Layout, Margin,
    Memory, Panel, RichText, Stroke, ViewportBuilder, Visuals,
};

use ortres_client::connection::{AccessToken, ConnectionStatus};

use crate::i18n::{I18n, msg, system_locales};
use crate::instance::{Instance, Request};
use crate::local_server::{LocalServer, Plan, Status};
use crate::server::{Server, ServerError, ServerTarget};
use crate::shortcuts::{Shortcuts, WindowState};
use crate::tray::{self, Ending, Labels, Repaint, RunError, TrayCommand, TraySender, UpdateLabel};
use crate::unported::{Screen, SettingsSection, open_unported};
use crate::update::{Phase, Updates};
use crate::views::changes::{Changes, Selection};
use crate::views::composer::Composer;
use crate::views::palette::Palette;
use crate::views::settings::{self, ClientSettings, LANGUAGE, Settings, THEME};
use crate::views::sidebar::Sidebar;
use crate::views::timeline::Timeline;
use crate::views::{Action, ViewContext, color};
use crate::window_shell::{MIN_WINDOW_HEIGHT, MIN_WINDOW_WIDTH, Theme, WindowShell, tokens};

pub(crate) const APP_NAME: &str = "Ortres";
const INITIAL_SIZE: [f32; 2] = [1280.0, 800.0];

// The web app's font stacks, as files the systems ship.
const UI_FONTS: &[&str] = &[
    "C:/Windows/Fonts/segoeui.ttf",
    "/System/Library/Fonts/SFNS.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];
const MONO_FONTS: &[&str] = &[
    "C:/Windows/Fonts/consola.ttf",
    "/System/Library/Fonts/SFNSMono.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
];

/// What the app starts with.
#[derive(Default)]
pub struct Setup {
    /// A server that runs already.
    pub target: Option<ServerTarget>,
    /// The server to start, once the first window is there.
    pub plan: Option<Plan>,
    /// Off in a build that is not installed or has no feed.
    pub updates: Option<Arc<Updates>>,
    /// Without a window until something asks for one.
    pub background: bool,
}

/// Runs until the user quits. `instance` brings the requests of later starts.
pub fn run(setup: Setup, instance: Option<&mut Instance>) -> Result<Ending, RunError> {
    let Setup {
        target,
        plan,
        updates,
        background,
    } = setup;
    let offered = updates.clone();
    let options = || eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_icon(tray::app_icon())
            .with_inner_size(INITIAL_SIZE)
            .with_min_inner_size([MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT]),
        ..Default::default()
    };
    tray::run(
        options,
        |send| {
            let send = Arc::clone(send);
            Box::new(move |ctx: &egui::Context| {
                let mut app = App::new(ctx);
                app.updates = updates;
                app.plan = plan.map(|plan| (plan, send));
                if let Some(path) = settings::default_path(|name| std::env::var(name).ok()) {
                    app.load_preferences(path, ctx);
                }
                if let Some(target) = target {
                    app.connect(target, ctx);
                }
                app
            })
        },
        |send| {
            if let Some(updates) = offered {
                let send = Arc::clone(&send);
                updates.on_change(move || {
                    send(TrayCommand::Refresh);
                });
            }
            let listening = instance.map(|instance| {
                instance.listen(move |request| {
                    send(match request {
                        Request::Open => TrayCommand::Open,
                        Request::Stay => TrayCommand::Refresh,
                        Request::Quit => TrayCommand::Quit,
                    })
                })
            });
            if let Some(Err(error)) = listening {
                eprintln!("Another start will not find this one: {error}");
            }
        },
        background,
    )
}

fn install_font(fonts: &mut FontDefinitions, family: FontFamily, paths: &[&str]) {
    let Some((path, bytes)) = paths
        .iter()
        .find_map(|path| Some((*path, std::fs::read(Path::new(path)).ok()?)))
    else {
        return;
    };
    fonts
        .font_data
        .insert(path.to_string(), Arc::new(FontData::from_owned(bytes)));
    fonts
        .families
        .entry(family)
        .or_default()
        .insert(0, path.to_string());
}

fn visuals(theme: Theme) -> Visuals {
    let tokens = tokens(theme);
    let mut visuals = match theme {
        Theme::Light => Visuals::light(),
        Theme::Dark => Visuals::dark(),
    };
    visuals.override_text_color = Some(color(tokens.foreground));
    visuals.panel_fill = color(tokens.background);
    visuals.window_fill = color(tokens.card);
    visuals.hyperlink_color = color(tokens.accent);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, color(tokens.border));
    visuals
}

fn egui_theme(theme: Theme) -> egui::Theme {
    match theme {
        Theme::Light => egui::Theme::Light,
        Theme::Dark => egui::Theme::Dark,
    }
}

pub struct App {
    shell: WindowShell,
    right_panel_open: bool,
    /// The server's address.
    address: Option<String>,
    server: Option<Server>,
    /// After the connection, which stops first.
    local_server: Option<LocalServer>,
    /// Taken when the server starts.
    plan: Option<(Plan, TraySender)>,
    /// Why the app's own server does not run.
    local_failure: Option<String>,
    /// What the app's own server says it is still doing before it is ready.
    local_progress: Option<String>,
    /// The token of the app's own server.
    session: Option<String>,
    updates: Option<Arc<Updates>>,
    repaint: Repaint,
    /// Shown until the next action.
    error: Option<String>,
    screen: Screen,
    i18n: I18n,
    preferences: ClientSettings,
    system_locales: Vec<String>,
    sidebar: Sidebar,
    timeline: Timeline,
    changes: Changes,
    composer: Composer,
    settings: Settings,
    palette: Palette,
    palette_open: bool,
    shortcuts: Shortcuts,
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        let [width, height] = INITIAL_SIZE;
        let mut shell = WindowShell::new(Theme::Light, width, height);
        shell.set_theme_choice(None, ctx.system_theme() == Some(egui::Theme::Dark));
        shell.set_right_panel_open(false);
        let mut app = Self {
            shell,
            right_panel_open: false,
            address: None,
            server: None,
            local_server: None,
            plan: None,
            local_failure: None,
            local_progress: None,
            session: None,
            updates: None,
            repaint: Repaint::default(),
            error: None,
            screen: Screen::Home,
            i18n: I18n::default(),
            preferences: ClientSettings::default(),
            system_locales: system_locales(),
            sidebar: Sidebar::default(),
            timeline: Timeline::default(),
            changes: Changes::default(),
            composer: Composer::default(),
            settings: Settings::default(),
            palette: Palette::default(),
            palette_open: false,
            shortcuts: Shortcuts::default(),
        };
        app.attach(ctx);
        app
    }

    /// Prepares the context of a new window, the first one or one opened from the tray.
    pub fn attach(&mut self, ctx: &egui::Context) {
        let mut fonts = FontDefinitions::default();
        install_font(&mut fonts, FontFamily::Proportional, UI_FONTS);
        install_font(&mut fonts, FontFamily::Monospace, MONO_FONTS);
        ctx.set_fonts(fonts);
        for theme in [Theme::Light, Theme::Dark] {
            ctx.set_visuals_of(egui_theme(theme), visuals(theme));
        }
        ctx.set_theme(egui_theme(self.shell.theme()));
        self.repaint.attach(ctx);
    }

    /// Lets the closed window's context go and returns egui's state for the next window.
    pub fn detach(&mut self) -> Option<Memory> {
        self.timeline.detach();
        self.changes.detach();
        self.composer.detach();
        let mut memory = self.repaint.detach()?.memory(Memory::clone);
        memory.caches = Default::default();
        Some(memory)
    }

    pub fn tray_labels(&self) -> Labels {
        let vars = [("app", APP_NAME)];
        Labels {
            open: self.i18n.with("Open {app}", &vars),
            update: self.update_label(),
            quit: self.i18n.with("Quit {app}", &vars),
        }
    }

    fn update_label(&self) -> Option<UpdateLabel> {
        let (text, version, enabled) = match self.updates.as_ref()?.phase() {
            Phase::Nothing => return None,
            Phase::Available(version) => (msg("Update to {version}"), version, true),
            Phase::Installing(version) => (msg("Downloading update {version}"), version, false),
            Phase::Installed => (msg("Restart to update"), String::new(), true),
            Phase::Failed(version) => (msg("Retry update"), version, true),
        };
        Some(UpdateLabel {
            text: self.i18n.with(text, &[("version", &version)]),
            enabled,
        })
    }

    /// Goes on with the update; whether the app has to start again for it.
    pub fn click_update(&self) -> bool {
        self.updates.as_ref().is_some_and(|updates| updates.click())
    }

    pub fn connect(&mut self, target: ServerTarget, ctx: &egui::Context) {
        self.repaint.attach(ctx);
        let opened = Server::open(&target, self.repaint.clone());
        self.take_server(target.address, opened);
    }

    fn take_server(&mut self, address: String, opened: Result<Server, ServerError>) {
        self.address = Some(address);
        match opened {
            Ok(server) => self.server = Some(server),
            Err(error) => self.error = Some(error.to_string()),
        }
    }

    /// Starts this app's own server, the first time it is called.
    pub fn start_server(&mut self) {
        let Some((plan, send)) = self.plan.take() else {
            return;
        };
        let changed = move || {
            send(TrayCommand::Refresh);
        };
        match LocalServer::start(&plan, changed) {
            Ok(server) => self.local_server = Some(server),
            Err(error) => self.local_failure = Some(error.to_string()),
        }
        self.repaint.request();
    }

    /// Takes in what happened to this app's own server.
    pub fn refresh(&mut self) {
        let page_error = self
            .local_server
            .as_ref()
            .and_then(LocalServer::take_page_error);
        if page_error.is_some() {
            self.error = page_error;
        }
        match self.local_server.as_ref().map(LocalServer::status) {
            None | Some(Status::Starting) => {}
            Some(Status::Progress(message)) => {
                if self.local_progress.as_deref() != Some(message.as_str()) {
                    self.local_progress = Some(message);
                }
            }
            Some(Status::Failed(reason)) => {
                self.local_progress = None;
                self.local_failure = Some(reason);
            }
            Some(Status::Ready { address, token }) => {
                self.local_progress = None;
                self.local_failure = None;
                self.use_session(address, token);
            }
        }
        self.repaint.request();
    }

    fn use_session(&mut self, address: String, token: String) {
        if let Some(server) = &self.server
            && self.address.as_ref() == Some(&address)
        {
            if self.session.as_ref() != Some(&token) {
                server.connection.set_token(AccessToken::new(token.clone()));
                self.session = Some(token);
            }
            return;
        }
        if self.server.is_some() {
            // Its threads were read over a connection that is going away.
            self.open_screen(Screen::Home);
        }
        self.session = Some(token.clone());
        let opened = Server::open_with_token(&address, token, self.repaint.clone());
        self.take_server(address, opened);
    }

    /// A session ends some day, and the app's own server gives it another.
    fn renew_session(&mut self) {
        let refused = self.server.as_ref().is_some_and(|server| {
            matches!(
                server.connection.status(),
                ConnectionStatus::AuthenticationNeeded { .. }
            )
        });
        if refused && let Some(server) = &mut self.local_server {
            server.renew();
        }
    }

    /// Reads this device's preferences from `path` and applies them.
    pub fn load_preferences(&mut self, path: PathBuf, ctx: &egui::Context) {
        let (preferences, error) = ClientSettings::load(path);
        self.preferences = preferences;
        self.settings
            .report_preferences_error(error.map(|error| error.to_string()));
        self.apply_theme(ctx);
        self.apply_language();
    }

    fn apply_theme(&mut self, ctx: &egui::Context) {
        let choice = match self.preferences.choice(THEME) {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            _ => None,
        };
        let system_dark = ctx.system_theme() == Some(egui::Theme::Dark);
        self.shell.set_theme_choice(choice, system_dark);
        ctx.set_theme(egui_theme(self.shell.theme()));
    }

    fn apply_language(&mut self) {
        let language = self.preferences.choice(LANGUAGE);
        if let Err(error) = self.i18n.set_language(language, &self.system_locales) {
            self.settings
                .report_preferences_error(Some(error.to_string()));
        }
    }

    fn set_preference(&mut self, key: &str, value: serde_json::Value, ctx: &egui::Context) {
        let saved = self.preferences.set(key, value);
        self.settings
            .report_preferences_error(saved.err().map(|error| error.to_string()));
        if key == THEME.key {
            self.apply_theme(ctx);
        } else if key == LANGUAGE.key {
            self.apply_language();
        }
    }

    fn toggle_right_panel(&mut self) {
        self.right_panel_open = !self.right_panel_open;
        self.shell.set_right_panel_open(self.right_panel_open);
    }

    fn show_changes(&mut self, selection: Selection) {
        if let Screen::Thread { thread_id, .. } = &self.screen {
            self.changes.open(thread_id, selection);
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        let next = self.shell.theme().toggled();
        self.set_preference(THEME.key, next.as_str().into(), ctx);
    }

    fn set_palette_open(&mut self, open: bool, ctx: &egui::Context) {
        if open == self.palette_open {
            return;
        }
        self.palette_open = open;
        if open {
            self.palette.open(ctx);
        } else {
            self.palette.close(ctx);
        }
    }

    /// Runs the shortcuts of this frame before any widget reads its keys.
    fn read_keys(&mut self, ctx: &egui::Context) {
        let state = WindowState {
            server: self.server.as_ref(),
            screen: &self.screen,
            sidebar: &self.sidebar,
            palette_open: self.palette_open,
            right_panel_open: self.right_panel_open,
        };
        for action in self.shortcuts.handle(ctx, &state) {
            self.apply(action, ctx);
        }
        if self.palette_open {
            self.palette.take_keys(ctx);
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        self.error = None;
        if matches!(action, Action::Open(_)) {
            self.set_palette_open(false, ctx);
        }
        match action {
            Action::TogglePalette => self.set_palette_open(!self.palette_open, ctx),
            Action::ToggleTheme => self.toggle_theme(ctx),
            Action::ToggleRightPanel => self.toggle_right_panel(),
            Action::ShowChanges(selection) => self.show_changes(selection),
            Action::ToggleChanges if self.changes.is_open() => self.changes.close(),
            Action::ToggleChanges => self.show_changes(Selection::Thread),
            Action::SetPreference { key, value } => self.set_preference(&key, value, ctx),
            Action::Open(
                screen @ (Screen::Home
                | Screen::Thread { .. }
                | Screen::Settings(SettingsSection::Root)),
            ) => self.open_screen(screen),
            Action::Open(screen) => {
                let Some(address) = &self.address else { return };
                let page = screen.clone();
                let opens = self.local_server.as_ref().is_some_and(|server| {
                    server.open_page(move |address, credential| {
                        open_unported(address, &page, credential)
                            .map(drop)
                            .map_err(|error| error.to_string())
                    })
                });
                if !opens && let Err(error) = open_unported(address, &screen, None) {
                    self.error = Some(error.to_string());
                }
            }
        }
    }

    fn open_screen(&mut self, screen: Screen) {
        if !matches!(screen, Screen::Thread { .. }) {
            self.timeline.close();
            self.composer.leave_thread();
        }
        self.changes.close();
        self.screen = screen;
    }

    /// What the content area says when there is no screen to draw.
    fn notice(&self) -> String {
        if let Some(error) = &self.error {
            return self.i18n.t(error);
        }
        if let Some(reason) = &self.local_failure {
            return format!("{}\n{reason}", self.i18n.t("Ortres could not start"));
        }
        if let Some(progress) = &self.local_progress {
            return self.i18n.t(progress);
        }
        match self
            .server
            .as_ref()
            .map(|server| server.connection.status())
        {
            None if self.local_server.is_some() || self.plan.is_some() => {
                self.i18n.t("Connecting…")
            }
            None => self.i18n.t("Not connected"),
            Some(ConnectionStatus::Connected) => self.i18n.t("Choose a thread"),
            Some(ConnectionStatus::Connecting { .. }) => self.i18n.t("Connecting…"),
            Some(ConnectionStatus::Disconnected) => self.i18n.t("Not connected"),
            Some(
                ConnectionStatus::Offline { reason, .. }
                | ConnectionStatus::AuthenticationNeeded { reason },
            ) => self.i18n.t(&reason),
        }
    }

    fn title_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .selectable_label(self.right_panel_open, self.i18n.t("Panel"))
                    .on_hover_text(self.i18n.t("Toggle right panel"))
                    .clicked()
                {
                    self.toggle_right_panel();
                }
                let label = match self.shell.theme() {
                    Theme::Light => self.i18n.t("Dark"),
                    Theme::Dark => self.i18n.t("Light"),
                };
                let hint = self.i18n.t("Change theme");
                if ui.button(label).on_hover_text(hint).clicked() {
                    self.toggle_theme(ui.ctx());
                }
                if matches!(self.screen, Screen::Thread { .. })
                    && ui
                        .selectable_label(self.changes.is_open(), self.i18n.t("Changes"))
                        .on_hover_text(self.i18n.t("Open changes"))
                        .clicked()
                {
                    self.apply(Action::ToggleChanges, ui.ctx());
                }
            });
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if let Some(system) = ui.ctx().system_theme() {
            self.shell.set_system_theme(system == egui::Theme::Dark);
            ui.ctx().set_theme(egui_theme(self.shell.theme()));
        }
        self.renew_session();
        self.read_keys(ui.ctx());
        let size = ui.max_rect().size();
        self.shell.resize(size.x, size.y);
        let layout = self.shell.layout();
        let tokens = self.shell.tokens();
        let background = Frame::new()
            .fill(color(tokens.background))
            .inner_margin(Margin::same(12));
        let side = background.fill(color(tokens.card));

        Panel::top("title-bar")
            .exact_size(layout.titlebar_height)
            .frame(side.inner_margin(Margin::symmetric(12, 0)))
            .show(ui, |ui| self.title_bar(ui));
        let mut action = None;
        let cx = ViewContext {
            server: self.server.as_ref(),
            i18n: &self.i18n,
            tokens: &tokens,
            screen: &self.screen,
            preferences: &self.preferences,
        };
        Panel::left("sidebar")
            .exact_size(layout.sidebar.width)
            .resizable(false)
            .frame(side)
            .show(ui, |ui| {
                action = self.sidebar.show(ui, &cx);
            });
        if let Some(panel) = layout.right_panel {
            Panel::right("right-panel")
                .exact_size(panel.width)
                .resizable(false)
                .frame(side)
                .show(ui, |_ui| {});
        }
        // Drawn first: a bottom panel has to claim its height before the central one.
        if matches!(self.screen, Screen::Thread { .. }) && !self.changes.is_open() {
            let sent = Panel::bottom("composer")
                .frame(background)
                .show(ui, |ui| self.composer.show(ui, &cx));
            action = action.or(sent.inner);
        }
        let notice = self.notice();
        CentralPanel::default().frame(background).show(ui, |ui| {
            let asked = match &self.screen {
                Screen::Thread { .. } if self.error.is_none() && self.changes.is_open() => {
                    self.changes.show(ui, &cx)
                }
                Screen::Thread { .. } if self.error.is_none() => self.timeline.show(ui, &cx),
                Screen::Settings(_) if self.error.is_none() => self.settings.show(ui, &cx),
                _ => {
                    ui.centered_and_justified(|ui| {
                        ui.label(RichText::new(notice).color(color(tokens.muted)));
                    });
                    None
                }
            };
            action = action.take().or(asked);
        });
        if self.palette_open
            && let Some(picked) = self.palette.show(ui, &cx, &self.shortcuts)
        {
            // Picking anything closes the palette.
            if picked != Action::TogglePalette {
                self.set_palette_open(false, ui.ctx());
            }
            action = Some(picked);
        }
        if let Some(action) = action {
            self.apply(action, ui.ctx());
        }
    }
}

#[cfg(test)]
impl App {
    pub(crate) fn open_settings(&mut self) {
        self.screen = Screen::Settings(SettingsSection::Root);
    }

    pub(crate) fn settings_rows(&self) -> Option<&crate::views::settings::server::ServerRows> {
        self.settings.rows()
    }

    pub(crate) fn settings_idle(&self) -> bool {
        self.settings.idle()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use super::*;
    use eframe::egui::{
        Color32, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2, ViewportId,
    };

    fn frame(ctx: &egui::Context, app: &mut App) -> egui::FullOutput {
        frame_with(ctx, app, Vec::new())
    }

    fn frame_with(ctx: &egui::Context, app: &mut App, events: Vec<Event>) -> egui::FullOutput {
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.show(ui));
        output.textures_delta.clear();
        output
    }

    #[test]
    fn stops_repainting_when_nothing_changes() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        for _ in 0..5 {
            frame(&ctx, &mut app);
        }
        let output = frame(&ctx, &mut app);
        let delay = output.viewport_output[&ViewportId::ROOT].repaint_delay;
        assert_eq!(delay, Duration::MAX);
    }

    #[test]
    fn every_theme_color_is_a_valid_hex_value() {
        for theme in [Theme::Light, Theme::Dark] {
            let tokens = tokens(theme);
            for hex in [
                tokens.background,
                tokens.foreground,
                tokens.card,
                tokens.border,
                tokens.muted,
                tokens.accent,
            ] {
                assert!(Color32::from_hex(hex).is_ok(), "{hex}");
            }
        }
    }

    #[test]
    fn sidebar_fills_the_height_below_the_title_bar() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        frame(&ctx, &mut app);
        let output = frame(&ctx, &mut app);
        let card = color(app.shell.tokens().card);
        let sidebar = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(rect) if rect.fill == card && rect.rect.top() > 0.0 => {
                    Some(rect.rect)
                }
                _ => None,
            });
        let sidebar = sidebar.expect("sidebar");
        // The separator line takes the last point of the width.
        assert_eq!((sidebar.width(), sidebar.bottom()), (263.0, 800.0));
    }

    fn click_text(ctx: &egui::Context, app: &mut App, text: &str) {
        let output = frame(ctx, app);
        let pos = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(shape) if shape.galley.text() == text => {
                    Some(shape.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("text on screen");
        for pressed in [true, false] {
            let button = Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame_with(ctx, app, vec![Event::PointerMoved(pos), button]);
        }
    }

    #[test]
    fn title_bar_buttons_toggle_the_theme_and_the_right_panel() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        frame(&ctx, &mut app);
        assert_eq!(app.shell.theme(), Theme::Light);
        click_text(&ctx, &mut app, "Dark");
        assert_eq!(app.shell.theme(), Theme::Dark);
        assert_eq!(ctx.theme(), egui::Theme::Dark);
        click_text(&ctx, &mut app, "Light");
        assert_eq!(app.shell.theme(), Theme::Light);
        click_text(&ctx, &mut app, "Panel");
        assert!(app.shell.layout().right_panel.is_some());
        click_text(&ctx, &mut app, "Panel");
        assert!(app.shell.layout().right_panel.is_none());
    }

    #[test]
    fn the_next_window_shows_what_the_closed_one_did() {
        let first = egui::Context::default();
        let mut app = App::new(&first);
        frame(&first, &mut app);
        click_text(&first, &mut app, "Dark");
        click_text(&first, &mut app, "Panel");
        app.screen = Screen::Settings(SettingsSection::Root);
        let scroll = egui::Id::unique("scroll");
        first.data_mut(|data| data.insert_temp(scroll, 42.0_f32));

        let memory = app.detach().expect("egui's state");
        let second = egui::Context::default();
        second.memory_mut(|current| *current = memory);
        app.attach(&second);
        // Long enough for the settings screen to fade in.
        for _ in 0..60 {
            frame(&second, &mut app);
        }
        let output = frame(&second, &mut app);
        assert_eq!(second.theme(), egui::Theme::Dark);
        let background = color(app.shell.tokens().background);
        assert_eq!(second.global_style().visuals.panel_fill, background);
        assert!(app.shell.layout().right_panel.is_some());
        assert!(matches!(app.screen, Screen::Settings(_)));
        assert_eq!(second.data(|data| data.get_temp(scroll)), Some(42.0_f32));
        let delay = output.viewport_output[&ViewportId::ROOT].repaint_delay;
        assert_eq!(delay, Duration::MAX);
        let font = egui::FontId::proportional(14.0);
        assert!(second.fonts_mut(|fonts| fonts.has_glyphs(&font, "Tiếng Việt")));
    }

    #[test]
    fn a_thread_shows_its_changes_until_they_are_closed() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        app.apply(Action::ToggleChanges, &ctx);
        assert!(!app.changes.is_open(), "there is no thread");
        let thread = |id: &str| {
            Action::Open(Screen::Thread {
                environment_id: "env".to_owned(),
                thread_id: id.to_owned(),
            })
        };
        app.apply(thread("a"), &ctx);
        click_text(&ctx, &mut app, "Changes");
        assert!(app.changes.is_open());
        frame(&ctx, &mut app);
        let escape = Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame_with(&ctx, &mut app, vec![escape]);
        assert!(!app.changes.is_open());
        app.apply(Action::ShowChanges(Selection::Turn("r".to_owned())), &ctx);
        click_text(&ctx, &mut app, "Close");
        assert!(!app.changes.is_open());
        app.apply(Action::ToggleChanges, &ctx);
        app.apply(thread("b"), &ctx);
        assert!(!app.changes.is_open());
    }

    #[test]
    fn the_tray_menu_names_the_app() {
        let app = App::new(&egui::Context::default());
        let labels = app.tray_labels();
        assert_eq!(labels.update, None);
        assert_eq!(
            (labels.open.as_str(), labels.quit.as_str()),
            ("Open Ortres", "Quit Ortres")
        );
    }

    /// Without the system's fonts, so it holds on every system: the fonts in the binary have
    /// each symbol.
    #[test]
    fn the_embedded_fonts_draw_every_symbol_the_views_use() {
        let ctx = egui::Context::default();
        ctx.run_ui(RawInput::default(), |_| {})
            .textures_delta
            .clear();
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let font = egui::FontId::new(14.0, family);
            // Signs no system's text font has: `egui_commonmark`'s copy button before and after a
            // click, the question's fold arrow and the signs in other labels.
            for symbol in ['🗐', '✔', '⏵', '⏷', '⚠', '↗', '⌘'] {
                let drawn = ctx.fonts_mut(|fonts| fonts.has_glyph(&font, symbol));
                assert!(drawn, "{symbol} in {font:?}");
            }
        }
    }

    #[test]
    fn draws_vietnamese_with_real_glyphs() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        frame(&ctx, &mut app);
        let text = "Tiếng Việt: đường, ơ, ư, ữ, ặ, ỹ";
        let font = egui::FontId::proportional(14.0);
        assert!(ctx.fonts_mut(|fonts| fonts.has_glyphs(&font, text)));
    }

    #[test]
    fn a_keybinding_opens_the_palette_and_escape_closes_it() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let config = serde_json::json!({ "keybindings": [{ "command": "commandPalette.toggle",
            "shortcut": { "key": "k", "modKey": true, "shiftKey": false, "altKey": false,
                "ctrlKey": false, "metaKey": false } }] });
        app.shortcuts.read(Some(Arc::new(config)));
        frame(&ctx, &mut app);
        let mac = cfg!(target_os = "macos");
        let key = |key, modifiers| Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let modifiers = Modifiers {
            command: true,
            ctrl: !mac,
            mac_cmd: mac,
            ..Modifiers::NONE
        };
        frame_with(&ctx, &mut app, vec![key(egui::Key::K, modifiers)]);
        assert!(app.palette_open);
        frame(&ctx, &mut app);
        assert!(ctx.text_edit_focused());
        frame_with(
            &ctx,
            &mut app,
            vec![key(egui::Key::Escape, Modifiers::NONE)],
        );
        assert!(!app.palette_open);
        frame(&ctx, &mut app);
        assert!(!ctx.text_edit_focused());
    }
}
