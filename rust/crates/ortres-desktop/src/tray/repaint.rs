//! Wakes the window, whichever egui context it has at the moment.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use eframe::egui;

/// Every window has its own egui context. Whatever outlives a window wakes it through this, and
/// does nothing while there is none.
#[derive(Clone, Default)]
pub struct Repaint(Arc<Mutex<Option<egui::Context>>>);

impl From<&egui::Context> for Repaint {
    fn from(ctx: &egui::Context) -> Self {
        let repaint = Self::default();
        repaint.attach(ctx);
        repaint
    }
}

impl Repaint {
    fn context(&self) -> MutexGuard<'_, Option<egui::Context>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn attach(&self, ctx: &egui::Context) {
        *self.context() = Some(ctx.clone());
    }

    /// Lets the closed window's context go. A request a view started there may still finish and
    /// wake that context, so it passes the wake on to the window that is open by then.
    pub fn detach(&self) -> Option<egui::Context> {
        let ctx = self.context().take()?;
        let next = self.clone();
        // The repaint callback would only see the first of these requests.
        ctx.set_repaint_observer(move |_| next.request());
        Some(ctx)
    }

    pub fn request(&self) {
        // Released first: egui calls back into this from a closed window's context.
        let ctx = self.context().clone();
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn counted() -> (egui::Context, Arc<AtomicUsize>) {
        let ctx = egui::Context::default();
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&wakes);
        ctx.set_repaint_observer(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
        });
        (ctx, wakes)
    }

    #[test]
    fn a_closed_window_passes_its_wakes_to_the_next_one() {
        let (first, first_wakes) = counted();
        let repaint = Repaint::from(&first);
        repaint.request();
        assert_eq!(first_wakes.load(Ordering::Relaxed), 1);

        assert!(repaint.detach().is_some());
        repaint.request();
        first.request_repaint();
        assert_eq!(first_wakes.load(Ordering::Relaxed), 1);

        let (second, second_wakes) = counted();
        repaint.attach(&second);
        first.request_repaint();
        first.request_repaint();
        repaint.request();
        assert_eq!(second_wakes.load(Ordering::Relaxed), 3);
    }
}
