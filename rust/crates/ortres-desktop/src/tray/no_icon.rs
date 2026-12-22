//! Linux: a tray icon would need GTK, so there is none and closing the window quits.

use std::sync::Arc;

use super::{Labels, TrayCommand};

#[derive(Debug, thiserror::Error)]
#[error("This system has no tray icon")]
pub struct TrayError;

pub enum TrayIcon {}

impl TrayIcon {
    pub fn create(
        _labels: &Labels,
        _send: Arc<dyn Fn(TrayCommand) + Send + Sync>,
    ) -> Result<Self, TrayError> {
        Err(TrayError)
    }

    pub fn is_shown(&self) -> bool {
        match *self {}
    }

    pub fn set_labels(&self, _labels: &Labels) {
        match *self {}
    }
}
