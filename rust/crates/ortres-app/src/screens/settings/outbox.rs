//! What a settings page asked of its model and has not sent to the server yet.

use std::sync::{Arc, Mutex};

pub struct Outbox<T>(Arc<Mutex<Vec<T>>>);

impl<T> Clone for Outbox<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Default for Outbox<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<T> Outbox<T> {
    pub fn push(&self, action: T) {
        if let Ok(mut actions) = self.0.lock() {
            actions.push(action);
        }
    }

    pub fn take(&self) -> Vec<T> {
        match self.0.lock() {
            Ok(mut actions) => actions.drain(..).collect(),
            Err(_) => Vec::new(),
        }
    }
}
