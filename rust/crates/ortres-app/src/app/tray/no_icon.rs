//! Linux: a tray icon would need GTK, so there is none.

use super::TrayCommand;
use crate::app::update_offer::Label;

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

    pub fn set_update(&self, _label: Option<&Label>) {
        match *self {}
    }

    pub fn is_shown(&self) -> bool {
        match *self {}
    }
}
