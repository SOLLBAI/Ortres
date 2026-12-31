//! Linux: a tray icon would need GTK, so there is none.

use super::TrayCommand;

#[derive(Debug, thiserror::Error)]
#[error("This system has no tray icon")]
pub struct TrayError;

pub enum TrayIcon {}

impl TrayIcon {
    pub fn create(
        _open: &str,
        _quit: &str,
        _send: impl Fn(TrayCommand) + Send + Sync + 'static,
    ) -> Result<Self, TrayError> {
        Err(TrayError)
    }

    pub fn is_shown(&self) -> bool {
        match *self {}
    }
}
