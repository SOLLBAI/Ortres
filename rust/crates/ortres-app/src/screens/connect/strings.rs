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

pub const SSH_TITLE: &str = "SSH verification required";
pub const SSH_DESCRIPTION: &str = "Enter the password or verification code required by {target}. Ortres passes your response to the local SSH process and keeps it in memory to reuse for this host. Ortres does not write it to disk.";
pub const SSH_NOTE: &str =
    "SSH keys may replace a password, but your server can still require a verification code.";
pub const SSH_EXPIRED: &str = "Expired";
pub const SSH_EXPIRED_NOTE: &str = "This SSH verification prompt expired. Try connecting again.";
pub const DISMISS: &str = "Dismiss";
pub const CONTINUE: &str = "Continue";
