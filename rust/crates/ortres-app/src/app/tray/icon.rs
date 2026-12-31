//! The icon and its menu, on the systems `tray-icon` serves without GTK.

use std::cell::Cell;
use std::sync::Arc;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

use super::TrayCommand;
use crate::app::update_offer::Label;

const OPEN: &str = "open";
const UPDATE: &str = "update";
const QUIT: &str = "quit";
const TOOLTIP: &str = "Ortres";
/// The pixels of the desktop app's tray picture, four bytes each, row by row.
const PICTURE: &[u8] = include_bytes!("icon.rgba");
const PICTURE_SIDE: u32 = 32;

#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    #[error(transparent)]
    Picture(#[from] tray_icon::BadIcon),
    #[error(transparent)]
    Menu(#[from] tray_icon::menu::Error),
    #[error(transparent)]
    Tray(#[from] tray_icon::Error),
}

/// Dropping it takes the icon away.
pub struct TrayIcon {
    icon: tray_icon::TrayIcon,
    menu: Menu,
    /// In the menu only while there is something to say about a new version.
    update: MenuItem,
    has_update: Cell<bool>,
}

fn clicked(event: &TrayIconEvent) -> Option<TrayCommand> {
    matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        }
    )
    .then_some(TrayCommand::Open)
}

fn chosen(event: &MenuEvent) -> Option<TrayCommand> {
    match event.id.as_ref() {
        OPEN => Some(TrayCommand::Open),
        UPDATE => Some(TrayCommand::Update),
        QUIT => Some(TrayCommand::Quit),
        _ => None,
    }
}

fn picture() -> Result<Icon, tray_icon::BadIcon> {
    Icon::from_rgba(PICTURE.to_vec(), PICTURE_SIDE, PICTURE_SIDE)
}

impl TrayIcon {
    /// Only on the main thread, once the event loop runs.
    pub fn create(
        open: &str,
        quit: &str,
        send: impl Fn(TrayCommand) + Send + Sync + 'static,
    ) -> Result<Self, TrayError> {
        let open = MenuItem::with_id(OPEN, open, true, None);
        let update = MenuItem::with_id(UPDATE, "", true, None);
        let quit = MenuItem::with_id(QUIT, quit, true, None);
        let menu = Menu::with_items(&[&open, &PredefinedMenuItem::separator(), &quit])?;
        let icon = TrayIconBuilder::new()
            .with_icon(picture()?)
            .with_tooltip(TOOLTIP)
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .build()?;
        let send = Arc::new(send);
        let on_menu = Arc::clone(&send);
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if let Some(command) = chosen(&event) {
                on_menu(command);
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let Some(command) = clicked(&event) {
                send(command);
            }
        }));
        Ok(Self {
            icon,
            menu,
            update,
            has_update: Cell::new(false),
        })
    }

    /// Whether the user can see it. Windows accepts an icon while its taskbar is not there, and
    /// only changing it tells.
    pub fn is_shown(&self) -> bool {
        self.icon.set_tooltip(Some(TOOLTIP)).is_ok()
    }

    pub fn set_update(&self, label: Option<&Label>) {
        if let Some(label) = label {
            self.update.set_text(&label.text);
            self.update.set_enabled(label.enabled);
        }
        if label.is_some() == self.has_update.get() {
            return;
        }
        let changed = if label.is_some() {
            self.menu.insert(&self.update, 1)
        } else {
            self.menu.remove(&self.update)
        };
        match changed {
            Ok(()) => self.has_update.set(label.is_some()),
            Err(error) => eprintln!("Could not change the tray menu: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use tray_icon::menu::MenuId;
    use tray_icon::{Rect, TrayIconId};

    use super::*;

    fn click(button: MouseButton, button_state: MouseButtonState) -> TrayIconEvent {
        TrayIconEvent::Click {
            id: TrayIconId::new("tray"),
            position: Default::default(),
            rect: Rect::default(),
            button,
            button_state,
        }
    }

    #[test]
    fn a_left_click_opens_the_window_once() {
        let up = click(MouseButton::Left, MouseButtonState::Up);
        assert_eq!(clicked(&up), Some(TrayCommand::Open));
        for other in [
            click(MouseButton::Left, MouseButtonState::Down),
            click(MouseButton::Right, MouseButtonState::Up),
            click(MouseButton::Middle, MouseButtonState::Up),
        ] {
            assert_eq!(clicked(&other), None, "{other:?}");
        }
    }

    #[test]
    fn the_menu_opens_updates_and_quits() {
        let choose = |id: &str| {
            chosen(&MenuEvent {
                id: MenuId::new(id),
            })
        };
        assert_eq!(choose(OPEN), Some(TrayCommand::Open));
        assert_eq!(choose(UPDATE), Some(TrayCommand::Update));
        assert_eq!(choose(QUIT), Some(TrayCommand::Quit));
        assert_eq!(choose("other"), None);
    }

    #[test]
    fn the_picture_is_readable() {
        assert!(picture().is_ok());
    }
}
