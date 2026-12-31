//! Whose voice input runs, so that it can be seen and ended from anywhere in the window, and
//! the dictation shortcut's hold to talk. Follows `voiceInputSession.ts` and
//! `useDictationShortcut.ts`.

use std::time::{Duration, Instant};

use gpui_kit::*;

use super::super::composer::state::{Composer, Part, preference};
use super::super::page::ThreadContext;

/// A shortcut held this long in `auto` mode ends the recording when it is let go.
const HOLD: Duration = Duration::from_millis(300);

/// The box whose voice input is not idle: it records, or says why that failed. It and its page
/// are held here, so that leaving them does not end the recording.
pub(super) struct Voiced {
    pub owner: Entity<Composer>,
    pub _page: Option<Entity<ThreadContext>>,
}

impl Global for Voiced {}

/// The dictation shortcut while it is down.
struct Press {
    key: String,
    modifiers: Modifiers,
    at: Instant,
}

impl Global for Press {}

/// The box whose voice input is not idle.
pub fn owner(cx: &App) -> Option<Entity<Composer>> {
    cx.try_global::<Voiced>().map(|voiced| voiced.owner.clone())
}

/// Calls `changed` when voice input starts or ends somewhere.
pub fn watch<V: 'static>(
    cx: &mut Context<V>,
    changed: impl FnMut(&mut V, &mut Context<V>) + 'static,
) -> Subscription {
    cx.observe_global::<Voiced>(changed)
}

/// What the window shows of a recording whose box is not on screen.
pub fn indicator(owner: Entity<Composer>, cx: &mut App) -> AnyView {
    Part::of(owner, Composer::draw_voice_indicator, cx)
}

/// The window draws this; `covered` while a sheet lies over the page.
pub fn cover(covered: bool, cx: &mut App) {
    if let Some(owner) = owner(cx) {
        owner.update(cx, |composer, _| composer.voice.covered = covered);
    }
}

/// The dictation shortcut went down. `true` when voice input that already runs took it;
/// otherwise the box on screen is to start.
pub fn pressed(key: &str, modifiers: Modifiers, cx: &mut App) -> bool {
    forget_press(cx);
    if let Some(owner) = owner(cx).filter(|owner| owner.read(cx).voice.is_busy()) {
        owner.update(cx, |composer, cx| composer.finish_voice(cx));
        return true;
    }
    cx.set_global(Press {
        key: key.to_owned(),
        modifiers,
        at: Instant::now(),
    });
    false
}

pub fn key_released(key: &str, cx: &mut App) {
    if cx.try_global::<Press>().is_some_and(|held| held.key == key) {
        let_go(cx);
    }
}

/// Letting a modifier of the chord go ends it too: macOS can omit the letter's release.
pub fn modifiers_changed(now: Modifiers, cx: &mut App) {
    let dropped = cx.try_global::<Press>().is_some_and(|held| {
        let had = held.modifiers;
        (had.control && !now.control)
            || (had.alt && !now.alt)
            || (had.shift && !now.shift)
            || (had.platform && !now.platform)
    });
    if dropped {
        let_go(cx);
    }
}

/// Another window came to the front, where the release would go unheard.
pub fn blurred(cx: &mut App) {
    let_go(cx);
}

pub(super) fn forget_press(cx: &mut App) {
    if cx.has_global::<Press>() {
        cx.remove_global::<Press>();
    }
}

/// Whether letting the shortcut go after `held` ends the recording.
pub(super) fn ends_on_release(mode: &str, held: Duration) -> bool {
    mode == "hold" || (mode != "toggle" && held >= HOLD)
}

fn let_go(cx: &mut App) {
    if !cx.has_global::<Press>() {
        return;
    }
    let held = cx.remove_global::<Press>().at.elapsed();
    let mode = preference(cx, "voiceShortcutMode").and_then(|mode| mode.as_str());
    if !ends_on_release(mode.unwrap_or("auto"), held) {
        return;
    }
    if let Some(owner) = owner(cx) {
        owner.update(cx, |composer, cx| composer.release_voice(cx));
    }
}

/// Ends voice input whose window is gone, as when it closes to the tray: nobody is recorded
/// without a window that shows it.
pub fn window_closed(cx: &mut App) {
    let Some(owner) = owner(cx) else {
        return;
    };
    let window = owner.read(cx).window_handle();
    if !cx.windows().contains(&window) {
        forget_press(cx);
        owner.update(cx, |composer, cx| composer.cancel_voice(cx));
    }
}
