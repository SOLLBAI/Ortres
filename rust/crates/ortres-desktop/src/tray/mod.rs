//! The tray icon and background mode: closing the window destroys it, with its graphics context,
//! and leaves the app, its connection and the tray icon running. Opening it again builds a new
//! window around the same [`App`].
//!
//! Hiding the window would be simpler, but keeps the graphics driver's memory.

mod place;
mod repaint;

#[cfg(any(windows, target_os = "macos"))]
mod icon;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "no_icon.rs"]
mod icon;

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Instant;

use eframe::egui::{self, IconData, Memory, ViewportCommand, ViewportId};
use eframe::{CreationContext, EframeWinitApplication, NativeOptions, UserEvent};
use winit::application::ApplicationHandler;
use winit::error::EventLoopError;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::platform::run_on_demand::EventLoopExtRunOnDemand as _;
use winit::window::{Window, WindowId};

use crate::app::{APP_NAME, App};
use icon::TrayIcon;
use place::Place;
pub use repaint::Repaint;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Open,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Labels {
    pub open: String,
    pub quit: String,
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error(transparent)]
    EventLoop(#[from] EventLoopError),
    #[error("Could not open the window, or it stopped drawing")]
    Window,
}

/// The app's picture, for the tray and the window.
pub fn app_icon() -> IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../assets/tray.png")).unwrap_or_default()
}

/// Builds the app inside its first window.
pub type CreateApp = Box<dyn FnOnce(&CreationContext<'_>) -> App>;

/// What stays when the window goes.
struct Session {
    create: Option<CreateApp>,
    app: Option<App>,
    /// egui's own state: scroll positions, open menus, text cursors.
    memory: Option<Memory>,
    place: Place,
    window: Weak<Window>,
    /// The user closed the window, as opposed to it failing.
    closed: bool,
}

impl Session {
    fn open(&mut self, creation: &CreationContext<'_>) {
        let ctx = &creation.egui_ctx;
        self.closed = false;
        if let Some(memory) = self.memory.take() {
            ctx.memory_mut(|current| *current = memory);
        }
        if let Some(app) = &mut self.app {
            app.attach(ctx);
        } else if let Some(create) = self.create.take() {
            self.app = Some(create(creation));
        }
        if let Some(window) = creation.winit_window() {
            self.window = Arc::downgrade(window);
            self.place.restore(window);
        }
        if self.place.maximized() {
            // Not on the window itself: that would show it before it has drawn anything.
            ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
        }
    }

    fn release(&mut self) {
        self.memory = self.app.as_mut().and_then(App::detach);
    }

    fn focus(&self) {
        if let Some(window) = self.window.upgrade() {
            window.set_minimized(false);
            window.focus_window();
        }
    }
}

struct SessionWindow<'a>(&'a RefCell<Session>);

impl eframe::App for SessionWindow<'_> {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let mut session = self.0.borrow_mut();
        session.closed = ctx.input(|input| input.viewport().close_requested());
        if let Some(window) = frame.winit_window() {
            session.place.observe(window);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.0.borrow_mut().app {
            app.show(ui);
        }
    }
}

struct Tray {
    icon: Option<TrayIcon>,
    labels: Option<Labels>,
    commands: Receiver<TrayCommand>,
    send: Arc<dyn Fn(TrayCommand) + Send + Sync>,
}

impl Tray {
    fn new(event_loop: &EventLoop<UserEvent>) -> Self {
        let (sender, commands) = channel();
        // The proxy is not `Sync` everywhere.
        let proxy = Mutex::new(event_loop.create_proxy());
        let send = Arc::new(move |command| {
            // Both fail only when the app is already ending.
            let _ = sender.send(command);
            // eframe owns the event type; an outdated repaint wakes the loop and does no more.
            let wake = UserEvent::RequestRepaint {
                viewport_id: ViewportId::ROOT,
                when: Instant::now(),
                cumulative_pass_nr: 0,
            };
            let proxy = proxy.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = proxy.send_event(wake);
        });
        Self {
            icon: None,
            labels: None,
            commands,
            send,
        }
    }

    /// Creates the icon the first time, and follows the app's language after that.
    fn update(&mut self, labels: Labels) {
        if self.labels.as_ref() == Some(&labels) {
            return;
        }
        if let Some(icon) = &self.icon {
            icon.set_labels(&labels);
        } else if self.labels.is_none() {
            match TrayIcon::create(&labels, Arc::clone(&self.send)) {
                Ok(icon) => self.icon = Some(icon),
                Err(error) if cfg!(target_os = "linux") => drop(error),
                Err(error) => eprintln!("Failed to show the tray icon: {error}"),
            }
        }
        self.labels = Some(labels);
    }

    fn is_shown(&self) -> bool {
        self.icon.as_ref().is_some_and(TrayIcon::is_shown)
    }
}

/// The event loop while there is a window: eframe's, plus the tray's commands.
struct Foreground<'a> {
    window: EframeWinitApplication<'a>,
    session: &'a RefCell<Session>,
    tray: &'a mut Tray,
    quit: bool,
}

impl Foreground<'_> {
    fn update_tray(&mut self) {
        let labels = self.session.borrow().app.as_ref().map(App::tray_labels);
        if let Some(labels) = labels {
            self.tray.update(labels);
        }
    }
}

impl ApplicationHandler<UserEvent> for Foreground<'_> {
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.window.new_events(event_loop, cause);
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.window.resumed(event_loop);
        self.update_tray();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.window.user_event(event_loop, event);
        while let Ok(command) = self.tray.commands.try_recv() {
            match command {
                TrayCommand::Open => self.session.borrow().focus(),
                TrayCommand::Quit => {
                    self.quit = true;
                    event_loop.exit();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let drawn = matches!(event, WindowEvent::RedrawRequested);
        self.window.window_event(event_loop, id, event);
        if drawn {
            self.update_tray();
        }
    }

    fn device_event(&mut self, event_loop: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        self.window.device_event(event_loop, id, event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.window.about_to_wait(event_loop);
    }

    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.window.suspended(event_loop);
    }

    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.window.exiting(event_loop);
    }

    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.window.memory_warning(event_loop);
    }
}

/// The event loop while there is no window: asleep until the tray says something.
struct Background<'a> {
    commands: &'a Receiver<TrayCommand>,
    command: Option<TrayCommand>,
}

impl Background<'_> {
    fn receive(&mut self, event_loop: &ActiveEventLoop) {
        while let Ok(command) = self.commands.try_recv() {
            // A second click on the icon must not undo Quit.
            if self.command != Some(TrayCommand::Quit) {
                self.command = Some(command);
            }
            event_loop.exit();
        }
    }
}

impl ApplicationHandler<UserEvent> for Background<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::Wait);
        self.receive(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: UserEvent) {
        self.receive(event_loop);
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AfterWindow {
    Quit,
    Background,
    Failed,
}

/// Without an icon nothing could bring the window back, so closing it quits.
fn after_window(quit: bool, closed: bool, tray_shown: impl FnOnce() -> bool) -> AfterWindow {
    if quit {
        AfterWindow::Quit
    } else if !closed {
        AfterWindow::Failed
    } else if tray_shown() {
        AfterWindow::Background
    } else {
        AfterWindow::Quit
    }
}

/// Runs the app until the user quits. `options` makes the options of each new window.
pub fn run(options: impl Fn() -> NativeOptions, create: CreateApp) -> Result<(), RunError> {
    let mut event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let mut tray = Tray::new(&event_loop);
    let session = RefCell::new(Session {
        create: Some(create),
        app: None,
        memory: None,
        place: Place::default(),
        window: Weak::new(),
        closed: false,
    });
    loop {
        let create_window = Box::new(|creation: &CreationContext<'_>| {
            session.borrow_mut().open(creation);
            Ok(Box::new(SessionWindow(&session)) as Box<dyn eframe::App>)
        });
        let mut foreground = Foreground {
            window: eframe::create_native(APP_NAME, options(), create_window, &event_loop),
            session: &session,
            tray: &mut tray,
            quit: false,
        };
        event_loop.run_app_on_demand(&mut foreground)?;
        let quit = foreground.quit;
        drop(foreground);

        let closed = session.borrow().closed;
        match after_window(quit, closed, || tray.is_shown()) {
            AfterWindow::Quit => return Ok(()),
            AfterWindow::Failed => return Err(RunError::Window),
            AfterWindow::Background => {}
        }
        session.borrow_mut().release();

        let mut background = Background {
            commands: &tray.commands,
            command: None,
        };
        event_loop.run_app_on_demand(&mut background)?;
        if background.command != Some(TrayCommand::Open) {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_window_stays_only_with_a_visible_icon() {
        let shown = || true;
        assert_eq!(after_window(false, true, shown), AfterWindow::Background);
        assert_eq!(after_window(false, true, || false), AfterWindow::Quit);
        assert_eq!(after_window(true, false, shown), AfterWindow::Quit);
        assert_eq!(after_window(true, true, shown), AfterWindow::Quit);
        assert_eq!(after_window(false, false, shown), AfterWindow::Failed);
    }

    #[test]
    fn the_picture_is_readable() {
        let icon = app_icon();
        assert_eq!((icon.width, icon.height), (32, 32));
        assert!(!icon.is_empty());
    }
}
