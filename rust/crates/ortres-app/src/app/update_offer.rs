//! What the window and the tray show of [`super::update`], and what a click on it does. Also the
//! start of the server, which a new version on trial holds back until its window has drawn.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::*;
use tokio::sync::Notify;

use super::local_server::Plan;
use super::update::{self, Phase, Updates};
use super::{own_server, tray};

// The words of the desktop app's tray menu.
const AVAILABLE: &str = "Update to {version}";
const INSTALLING: &str = "Downloading update {version}";
const INSTALLED: &str = "Restart to update";
const FAILED: &str = "Retry update";
// The words of the web app's question before it installs one.
const RESTART_TITLE: &str = "Install update {version} and restart Ortres?";
const INTERRUPTS: &str =
    "Any running tasks will be interrupted. Make sure you're ready before continuing.";

static RESTART: AtomicBool = AtomicBool::new(false);

/// Whether the app quit to start again.
pub fn restart_asked() -> bool {
    RESTART.load(Ordering::Relaxed)
}

/// The offer as it stands; views observe it.
#[derive(Default)]
pub struct Offer {
    updates: Option<Arc<Updates>>,
    phase: Phase,
}

impl Global for Offer {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub text: String,
    /// Off while the update is on its way.
    pub enabled: bool,
}

fn label_of(phase: &Phase) -> Option<Label> {
    let (text, version) = match phase {
        Phase::Nothing => return None,
        Phase::Available(version) => (AVAILABLE, version.as_str()),
        Phase::Installing(version) => (INSTALLING, version.as_str()),
        Phase::Installed(_) => (INSTALLED, ""),
        Phase::Failed(version) => (FAILED, version.as_str()),
    };
    Some(Label {
        text: text.replace("{version}", version),
        enabled: !matches!(phase, Phase::Installing(_)),
    })
}

/// What there is to say about a new version, if anything.
pub fn label(cx: &App) -> Option<Label> {
    label_of(&cx.try_global::<Offer>()?.phase)
}

fn note_restart() {
    RESTART.store(true, Ordering::Relaxed);
}

/// Quits to start again.
pub fn restart(cx: &mut App) {
    super::quit::request_with(note_restart, cx);
}

/// [`restart`] into the installed `version`, once the user agrees: it stops what is running.
fn restart_to_update(version: &str, cx: &mut App) {
    let question = super::quit::Question {
        title: RESTART_TITLE.replace("{version}", version),
        detail: INTERRUPTS.to_owned(),
        answer: "Restart",
    };
    super::quit::confirm(question, note_restart, cx);
}

/// Goes on with the update; once it is installed, the app starts again.
pub fn click(cx: &mut App) {
    let updates = cx
        .try_global::<Offer>()
        .and_then(|offer| offer.updates.clone());
    if let Some(updates) = updates
        && updates.click()
        && let Phase::Installed(version) = updates.phase()
    {
        restart_to_update(&version, cx);
    }
}

/// Follows the updates of this copy. Call after the tray has started.
pub fn follow(updates: Arc<Updates>, cx: &mut App) {
    let changed = Arc::new(Notify::new());
    let notify = Arc::clone(&changed);
    updates.on_change(move || notify.notify_one());
    cx.set_global(Offer {
        phase: updates.phase(),
        updates: Some(Arc::clone(&updates)),
    });
    cx.spawn(async move |cx| {
        loop {
            changed.notified().await;
            cx.update(|cx| show(updates.phase(), cx));
        }
    })
    .detach();
}

fn show(phase: Phase, cx: &mut App) {
    cx.update_global::<Offer, _>(|offer, _| offer.phase = phase);
    tray::set_update(label(cx), cx);
}

/// The plan of the server, until [`confirm`].
struct Held(Plan);

impl Global for Held {}

/// Starts the server of `plan`: at once, or for a new version on trial once [`drawn`] says so.
pub fn begin(plan: Option<Plan>, background: bool, cx: &mut App) {
    if let Some(plan) = plan {
        cx.set_global(Held(plan));
    }
    if background || std::env::var_os(update::STARTED_FILE_ENV).is_none() {
        confirm(cx);
    }
}

/// Call for every new window.
pub fn drawn(window: &mut Window) {
    // The second frame: the first has been drawn by then.
    window.on_next_frame(|window, _| window.on_next_frame(|_, cx| confirm(cx)));
}

/// Tells the launcher that this version works, and starts what a version that does not get this
/// far must not.
fn confirm(cx: &mut App) {
    if update::confirm_start() && cx.has_global::<Held>() {
        let Held(plan) = cx.remove_global::<Held>();
        own_server::start(plan, cx);
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn says_what_the_desktop_app_says() {
        let version = || "2.0.0".to_owned();
        let said = |phase| label_of(&phase).map(|label| (label.text, label.enabled));
        assert_eq!(said(Phase::Nothing), None);
        assert_eq!(
            said(Phase::Available(version())),
            Some(("Update to 2.0.0".to_owned(), true))
        );
        assert_eq!(
            said(Phase::Installing(version())),
            Some(("Downloading update 2.0.0".to_owned(), false))
        );
        assert_eq!(
            said(Phase::Installed(version())),
            Some(("Restart to update".to_owned(), true))
        );
        assert_eq!(
            said(Phase::Failed(version())),
            Some(("Retry update".to_owned(), true))
        );
    }

    fn quits(cx: &mut gpui_kit::TestAppContext) -> usize {
        cx.update(|cx| {
            cx.try_global::<crate::app::quit::tests::Quits>()
                .map_or(0, |quits| quits.0)
        })
    }

    #[gpui_kit::test]
    fn no_restart_without_a_yes_and_cancel_keeps_the_offer(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::super::window::open);
        cx.run_until_parked();
        cx.update(|cx| {
            cx.set_global(Offer {
                updates: None,
                phase: Phase::Installed("2.0.0".to_owned()),
            });
            restart_to_update("2.0.0", cx);
        });
        cx.run_until_parked();
        let (title, detail) = cx.pending_prompt().unwrap();
        assert_eq!(title, "Install update 2.0.0 and restart Ortres?");
        assert_eq!(detail, INTERRUPTS);
        assert_eq!(quits(cx), 0);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(quits(cx), 0);
        cx.update(|cx| {
            assert_eq!(cx.windows().len(), 1);
            assert_eq!(label(cx).unwrap().text, "Restart to update");
        });

        // Asked again, and only once for two clicks.
        cx.update(|cx| {
            restart_to_update("2.0.0", cx);
            restart_to_update("2.0.0", cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Restart");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(quits(cx), 1);
    }

    #[gpui_kit::test]
    fn from_the_tray_the_window_comes_back_to_ask(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| restart_to_update("2.0.0", cx));
        cx.run_until_parked();
        // The question waits a moment for the window that is on its way.
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        assert!(cx.has_pending_prompt());
        assert_eq!(quits(cx), 0);
    }
}
