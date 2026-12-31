//! Copy of `PairingRouteSurface.tsx`; "this browser" is "this app" here.

pub const CONFIRM_TITLE: &str = "Add this backend?";
pub const CONFIRM: &str = "This link adds a backend to this app. Continue only if you trust it.";
pub const ADD: &str = "Add backend";
pub const CANCEL: &str = "Cancel";
pub const PAIRING_TITLE: &str = "Pairing backend";
pub const PAIRING: &str = "Connecting to this backend.";
pub const PAIRING_BUTTON: &str = "Pairing...";
pub const PAIRED_TITLE: &str = "Backend paired";
pub const FAILED_TITLE: &str = "Pairing failed";
pub const TRY_AGAIN: &str = "Try again";
pub const OPEN_APP: &str = "Open app";
pub const HOST: &str = "Host:";
pub const INVALID_HOST: &str = "This pairing link has an invalid backend host.";
pub const MISSING: &str = "This pairing link is missing its backend host or token.";

pub fn saved(label: &str) -> String {
    format!("{label} is saved in this app.")
}

pub fn failed(error: &str) -> String {
    format!(
        "{error} If the backend accepted this one-time token, request a new pairing link before retrying."
    )
}
