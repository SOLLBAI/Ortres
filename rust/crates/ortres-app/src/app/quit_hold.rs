//! The quit shortcut asks to be held, or pressed twice (`QuitHold.ts`), and says so on the
//! window (`QuitHoldOverlay.tsx`). The tray's "Quit" quits at once, as in the old app.

use std::time::{Duration, Instant};

use gpui_kit::*;
use serde_json::Value;

use crate::live::Live;
use crate::theme::Theme;

const HOLD: Duration = Duration::from_millis(1200);
const DOUBLE_PRESS: Duration = Duration::from_millis(500);
/// After a completed hold the app waits for the key to go up, or for this long without a repeat,
/// so that trailing repeats cannot reach the next app.
const RELEASE_GRACE: Duration = Duration::from_millis(600);
/// How long the hint of a hold stays after the keys went up.
const LINGER: Duration = Duration::from_millis(1200);

/// The setting `confirmQuit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Hold,
    DoubleClick,
    Direct,
}

impl Mode {
    /// Older files hold `true` or `false`.
    pub fn of(stored: &Value) -> Self {
        match (stored.as_str(), stored.as_bool()) {
            (Some("direct"), _) | (_, Some(false)) => Self::Direct,
            (Some("double-click"), _) => Self::DoubleClick,
            _ => Self::Hold,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expiry {
    Release,
    Quit,
}

/// The presses of the shortcut so far. Each event says whether the app quits now.
#[derive(Debug, Default)]
pub struct QuitHold {
    /// Q went down and was not seen going up. Some systems repeat a held key without saying so.
    down: bool,
    holding: bool,
    /// Held long enough, the next repeat completes the hold.
    armed: bool,
    quit_on_release: bool,
    /// The mode whose hint shows.
    hint: Option<Mode>,
    held_since: Option<Instant>,
    last_press: Option<Instant>,
    last_repeat: Option<Instant>,
    cadence: Duration,
    deadline: Option<(Instant, Expiry)>,
}

impl QuitHold {
    pub fn hint(&self) -> Option<Mode> {
        self.hint
    }

    /// When [`Self::expire`] is to be called.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline.map(|(at, _)| at)
    }

    /// A hold was completed: every further key is swallowed until the app quits.
    pub fn is_completing(&self) -> bool {
        self.quit_on_release
    }

    /// Ctrl+Q, or Cmd+Q, went down. `held` is the system saying that it is a repeat.
    pub fn press(&mut self, held: bool, mode: Mode, now: Instant) -> bool {
        let repeat = held || self.down;
        self.down = true;
        if repeat {
            let since = self.last_repeat.or(self.held_since);
            self.cadence = since.map_or(Duration::ZERO, |since| now - since);
            self.last_repeat = Some(now);
        }
        if self.quit_on_release {
            self.quit_after_quiet(now);
            return false;
        }
        if repeat {
            let long_enough = self.held_since.is_some_and(|since| now - since >= HOLD);
            if self.armed && long_enough {
                self.armed = false;
                self.quit_on_release = true;
                self.quit_after_quiet(now);
            }
            return false;
        }
        let previous = self.last_press.replace(now);
        self.release(false);
        if previous.is_some_and(|previous| now - previous <= DOUBLE_PRESS) {
            self.last_press = None;
            return true;
        }
        self.holding = true;
        self.held_since = Some(now);
        match mode {
            Mode::Direct => {
                self.release(false);
                self.last_press = None;
                return true;
            }
            Mode::DoubleClick => {
                self.hint = Some(mode);
                self.deadline = Some((now + DOUBLE_PRESS, Expiry::Release));
            }
            Mode::Hold => {
                self.hint = Some(mode);
                self.armed = true;
                self.deadline = Some((now + HOLD + RELEASE_GRACE, Expiry::Release));
            }
        }
        false
    }

    /// Q went up.
    pub fn q_up(&mut self) -> bool {
        self.down = false;
        let quits = self.quit_on_release;
        self.release(true);
        quits
    }

    /// Ctrl, or Cmd, went up. macOS then drops the release of Q.
    pub fn modifier_up(&mut self, now: Instant) {
        self.down = false;
        if self.quit_on_release {
            self.quit_after_quiet(now);
        } else {
            self.release(true);
        }
    }

    /// Another key than the shortcut went down.
    pub fn other_key(&mut self, held: bool) {
        if !held && !self.quit_on_release {
            self.down = false;
            self.last_press = None;
            self.release(false);
        }
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        match self.deadline {
            Some((at, what)) if at <= now => {
                let quits = what == Expiry::Quit;
                self.quit_on_release = false;
                self.release(false);
                if quits {
                    self.last_press = None;
                }
                quits
            }
            _ => false,
        }
    }

    fn quit_after_quiet(&mut self, now: Instant) {
        let quiet = RELEASE_GRACE.max(self.cadence * 2);
        self.deadline = Some((now + quiet, Expiry::Quit));
    }

    fn release(&mut self, keeps_double_hint: bool) {
        let keeps = keeps_double_hint && self.hint == Some(Mode::DoubleClick);
        self.holding = false;
        self.armed = false;
        self.quit_on_release = false;
        self.last_repeat = None;
        self.cadence = Duration::ZERO;
        if !keeps {
            self.hint = None;
            self.deadline = None;
        }
    }
}

#[derive(Default)]
struct Held {
    state: QuitHold,
    shown: Option<Mode>,
    timer: Option<Task<()>>,
    linger: Option<Task<()>>,
}

impl Global for Held {}

/// Runs one event through the state and follows what comes of it.
fn follow(cx: &mut App, event: impl FnOnce(&mut QuitHold, Instant) -> bool) {
    let now = Instant::now();
    let held = cx.default_global::<Held>();
    if event(&mut held.state, now) {
        super::quit::request(cx);
        return;
    }
    let before = held.shown;
    let hint = held.state.hint();
    let wait = held
        .state
        .deadline()
        .map(|at| at.saturating_duration_since(now));
    if hint.is_some() {
        held.shown = hint;
        held.linger = None;
    } else if held.shown == Some(Mode::DoubleClick) {
        held.shown = None;
    }
    let lingers = hint.is_none() && held.shown.is_some() && held.linger.is_none();
    let changed = held.shown != before;
    let timer = wait.map(|wait| {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(wait).await;
            cx.update(|cx| follow(cx, QuitHold::expire));
        })
    });
    cx.default_global::<Held>().timer = timer;
    if lingers {
        let linger = cx.spawn(async move |cx| {
            cx.background_executor().timer(LINGER).await;
            cx.update(|cx| {
                cx.default_global::<Held>().shown = None;
                cx.refresh_windows();
            });
        });
        cx.default_global::<Held>().linger = Some(linger);
    }
    if changed {
        cx.refresh_windows();
    }
}

fn command_held(modifiers: &Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.platform
    } else {
        modifiers.control
    }
}

/// For the window's root, before anything else takes the key.
pub fn key_down(event: &KeyDownEvent, _: &mut Window, cx: &mut App) {
    let modifiers = &event.keystroke.modifiers;
    let shortcut =
        command_held(modifiers) && !modifiers.alt && !modifiers.shift && event.keystroke.key == "q";
    let completing = cx.default_global::<Held>().state.is_completing();
    if shortcut {
        cx.stop_propagation();
        let stored = Live::get(cx).map_or(Value::Null, |live| {
            live.preferences().values()["confirmQuit"].clone()
        });
        let mode = Mode::of(&stored);
        let held = event.is_held;
        follow(cx, move |state, now| state.press(held, mode, now));
    } else if completing {
        cx.stop_propagation();
    } else {
        let held = event.is_held;
        follow(cx, move |state, _| {
            state.other_key(held);
            false
        });
    }
}

pub fn key_up(event: &KeyUpEvent, _: &mut Window, cx: &mut App) {
    if event.keystroke.key == "q" && cx.has_global::<Held>() {
        follow(cx, |state, _| state.q_up());
    }
}

pub fn modifiers_changed(event: &ModifiersChangedEvent, _: &mut Window, cx: &mut App) {
    if !command_held(&event.modifiers) && cx.has_global::<Held>() {
        follow(cx, |state, now| {
            state.modifier_up(now);
            false
        });
    }
}

/// The words of the hint.
pub fn message(mode: Mode) -> String {
    let shortcut = if cfg!(target_os = "macos") {
        "⌘Q"
    } else {
        "Ctrl+Q"
    };
    match mode {
        Mode::Hold => format!("Hold {shortcut} or press twice to quit"),
        _ => format!("Press {shortcut} again to quit"),
    }
}

pub fn overlay(theme: &Theme, cx: &App) -> Option<Div> {
    let mode = cx.try_global::<Held>()?.shown?;
    Some(
        div()
            .absolute()
            .top(relative(0.22))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                div()
                    .rounded_full()
                    .bg(theme.colors.foreground.opacity(0.95))
                    .px_8()
                    .py_4()
                    .text_2xl()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme.colors.background)
                    .shadow_xl()
                    .child(message(mode)),
            ),
    )
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn ms(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    #[test]
    fn the_setting_says_how_to_quit() {
        assert_eq!(Mode::of(&Value::Null), Mode::Hold);
        assert_eq!(Mode::of(&json!("hold")), Mode::Hold);
        assert_eq!(Mode::of(&json!(true)), Mode::Hold);
        assert_eq!(Mode::of(&json!("double-click")), Mode::DoubleClick);
        assert_eq!(Mode::of(&json!("direct")), Mode::Direct);
        assert_eq!(Mode::of(&json!(false)), Mode::Direct);
        assert!(QuitHold::default().press(false, Mode::Direct, Instant::now()));
    }

    #[test]
    fn a_hold_quits_once_it_is_long_enough_and_the_key_is_up() {
        let start = Instant::now();
        let mut hold = QuitHold::default();
        assert!(!hold.press(false, Mode::Hold, start));
        assert_eq!(hold.hint(), Some(Mode::Hold));
        // Repeats that the system does not mark are no second press.
        assert!(!hold.press(false, Mode::Hold, start + ms(400)));
        assert!(!hold.is_completing());
        assert!(!hold.press(true, Mode::Hold, start + ms(1250)));
        assert!(hold.is_completing());
        assert!(hold.q_up());
    }

    #[test]
    fn a_tap_does_not_quit() {
        let start = Instant::now();
        let mut hold = QuitHold::default();
        hold.press(false, Mode::Hold, start);
        assert!(!hold.q_up());
        assert_eq!(hold.hint(), None);
        assert!(!hold.expire(start + ms(5000)));
        assert!(!hold.press(false, Mode::Hold, start + ms(900)));
    }

    #[test]
    fn two_quick_presses_quit_and_another_key_between_them_does_not() {
        let start = Instant::now();
        let mut hold = QuitHold::default();
        hold.press(false, Mode::DoubleClick, start);
        hold.q_up();
        assert_eq!(hold.hint(), Some(Mode::DoubleClick));
        assert!(hold.press(false, Mode::DoubleClick, start + ms(300)));

        let mut hold = QuitHold::default();
        hold.press(false, Mode::DoubleClick, start);
        hold.q_up();
        hold.other_key(false);
        assert!(!hold.press(false, Mode::DoubleClick, start + ms(300)));

        let mut hold = QuitHold::default();
        hold.press(false, Mode::DoubleClick, start);
        hold.q_up();
        assert!(!hold.expire(start + ms(500)));
        assert_eq!(hold.hint(), None);
        assert!(!hold.press(false, Mode::DoubleClick, start + ms(600)));
    }

    #[test]
    fn a_completed_hold_quits_when_the_release_is_never_seen() {
        let start = Instant::now();
        let mut hold = QuitHold::default();
        hold.press(false, Mode::Hold, start);
        hold.press(true, Mode::Hold, start + ms(1200));
        hold.modifier_up(start + ms(1300));
        assert!(!hold.expire(start + ms(1400)));
        assert!(hold.expire(start + ms(4000)));
    }
}
