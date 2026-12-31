//! The contract every screen folder exports (F5, #4147).
//!
//! Each folder under `src/screens/` (or `src/shell/` for shell overlays) has
//! `SCREEN_ID`, `IMPLEMENTED` and a
//! `render` function with this signature. F5 creates the folders as
//! placeholders that open the web app on the same page; a later screen issue
//! replaces its folder, sets `IMPLEMENTED = true`, and leaves the registry and
//! shell lists untouched.

use gpui_kit::{AnyElement, Context, Window};

use super::Shell;

pub type ScreenRender = fn(&mut Shell, &mut Window, &mut Context<Shell>) -> AnyElement;
