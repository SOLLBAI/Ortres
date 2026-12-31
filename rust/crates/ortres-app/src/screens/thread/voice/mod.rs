//! Screen T4 (Voice input), issue #4221: the microphone in the message box, what it hears and
//! the text that comes back. Follows `ComposerSpeechButton.tsx` and the voice input controller.

pub mod api;
pub mod cleanup;
pub mod destination;
pub mod mic;
pub mod order;
mod owner;
pub mod pcm;
mod session;
pub mod setup;
pub mod strings;
#[cfg(test)]
mod tests;
mod view;

use gpui_kit::{AnyElement, Context, Window};

pub use owner::{
    blurred, cover, indicator, key_released, modifiers_changed, owner, pressed, watch,
    window_closed,
};
pub use session::Voice;

pub const SCREEN_ID: &str = "T4";
pub const IMPLEMENTED: bool = true;

/// The preference that holds where speech is transcribed; see [`destination::Destination`].
pub const DESTINATION: &str = "voiceAudioDestination";

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}
