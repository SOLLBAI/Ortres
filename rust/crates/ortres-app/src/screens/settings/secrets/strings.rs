//! Copy for Settings → Secrets, copied verbatim from the web app.

pub const SECRETS: &str = "Secrets";
pub const ADD_PROVIDER: &str = "Add provider";
pub const NO_SECRET_PROVIDERS: &str = "No secret providers configured.";
pub const NO_SECRET_PROVIDERS_DESCRIPTION: &str =
    "Add a 1Password account, then pick it as the source of a provider variable.";
pub const PROJECT_SCOPED_NOTE: &str =
    "Environment-wide setting. Select an environment to change it.";
pub const UPDATE_NEEDED: &str =
    "Update Ortres on {environment.label} to manage its secret providers.";
pub const CONNECT_DISCONNECTED: &str =
    "Connect an environment to manage the secret providers its provider variables read from.";
pub const ONE_PASSWORD_LABEL: &str = "1Password";
pub const UNSUPPORTED_PROVIDER: &str = "Unsupported provider ({kind})";
pub const TOGGLE_ACCOUNT_VISIBILITY: &str = "Toggle account visibility";
pub const CLICK_TO_REVEAL_ACCOUNT: &str = "Click to reveal account";
pub const CLICK_TO_HIDE_ACCOUNT: &str = "Click to hide account";
pub const EDIT: &str = "Edit";
pub const REMOVE: &str = "Remove";
pub const REMOVE_CONFIRM: &str = "Remove {label}?";
pub const CANCEL: &str = "Cancel";
pub const REMOVE_PROVIDER: &str = "Remove provider";
pub const NOTHING_READS: &str = "Nothing reads from {label}. The secrets themselves are untouched.";
pub const THESE_READ: &str =
    "These read from {label} and will be unset. The secrets themselves are untouched.";
pub const VOICE_USE: &str = "Voice · {provider}";
pub const EDIT_PROVIDER: &str = "Edit {label}";
pub const ADD_ONE_PASSWORD: &str = "Add a 1Password provider";
pub const DIALOG_DESCRIPTION: &str = "Provider variables on {environmentLabel} can read values from it by name. Values are read with the op CLI on that server when a provider starts.";
pub const NAME: &str = "Name";
pub const NAME_PLACEHOLDER: &str = "Personal";
pub const ACCOUNT: &str = "Account";
pub const ACCOUNT_PLACEHOLDER: &str = "my.1password.com";
pub const ACCOUNT_HELP: &str =
    "The account shorthand, sign-in address without https://, or ID that op account list shows.";
pub const SAVE_CHANGES: &str = "Save changes";
pub const NAME_REQUIRED: &str = "Enter a name.";
pub const ACCOUNT_REQUIRED: &str = "Enter the 1Password account.";
pub const NAME_NEEDS_ALNUM: &str = "The name needs at least one letter or digit.";
pub const NAME_EXISTS: &str = "A secret provider with this name exists.";
pub const ACCOUNT_INVALID: &str =
    "1Password account must be a shorthand, sign-in address, or ID with no spaces.";
pub const VALUE_SOURCE: &str = "Value";
pub const SOURCE_ARIA: &str = "{label} source";
pub const COULD_NOT_REACH_SERVER: &str = "Could not reach the server";
pub const CANNOT_CHECK_SECRETS: &str = "You cannot check secrets on this environment";
pub const CHECK_SECRET_HINT: &str = "Check that the secret resolves";
pub const CHECKING_SECRET: &str = "Checking the secret";
pub const SECRET_RESOLVED: &str = "Secret resolved";
pub const CHECK_FAILED: &str = "{label} failed: {detail}";
pub const CHECK_RESOLVED: &str = "{label} resolved";
pub const SECRET: &str = "Secret";
pub const REFERENCE_ARIA: &str = "{label} reference";
pub const INVALID_SECRET_REFERENCE: &str = "Enter a valid secret reference.";
pub const CHECK_LABEL: &str = "Check {label}";
pub const ONE_PASSWORD_REFERENCE_HINT: &str =
    "Use a 1Password reference like op://vault/item/field.";
pub const ONE_PASSWORD_REFERENCE_PLACEHOLDER: &str = "op://vault/item/field";
pub const LOADING: &str = "Loading";
pub const RETRY: &str = "Retry";
pub const SECRET_PROVIDERS: &str = "Secret providers";
pub const NOT_SAVED: &str = "Could not save the settings";
