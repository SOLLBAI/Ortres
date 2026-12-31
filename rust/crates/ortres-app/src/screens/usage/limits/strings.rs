//! Copy of the limits and prices from `UsageLimits.tsx`, `UsageLimitsPooled.tsx`,
//! `UsagePriceOverrides.tsx` and `usageLimitsCopy.ts`.

pub const USAGE: &str = "Usage";
pub const LIMITS: &str = "Limits";
pub const REFRESH_LIMITS: &str = "Refresh limits";
pub const OPEN: &str = "Open";
pub const OPEN_WEB: &str = "Open in the web app";
pub const CLOSE: &str = "Close";
pub const MODEL_PRICES: &str = "Model prices";
pub const CONNECT_FOR_LIMITS: &str = "Connect an environment to see limits.";
pub const NO_LIMITS: &str = "No provider on the selected environments reports subscription limits.";
pub const REFRESH_FAILED: &str = "Could not refresh limits";

pub const NO_SUBSCRIPTION_LIMITS: &str = "This account has no subscription limits.";
pub const READ_FAILED: &str = "Could not read limits.";
pub const NOTHING_REPORTED: &str = "No limits reported.";

pub const AHEAD: &str = "Ahead of pace: spending faster than the window elapses";
pub const ON_PACE: &str = "On pace with the window";
pub const UNDER: &str = "Under pace: headroom left for the rest of the window";

pub const LEFT: &str = "left";
pub const ZERO_CAP: &str = "$0 cap";
pub const PLAN: &str = "Plan";
pub const SIGNED_IN: &str = "Signed in";
pub const VIA: &str = "Via";
pub const LEFT_ROW: &str = "Left";
pub const RESETS: &str = "Resets";
pub const EVEN_PACE: &str = "Even pace";
pub const RESTORES: &str = "Restores";
pub const REVEAL_EMAIL: &str = "Click to reveal email";
pub const HIDE_EMAIL: &str = "Click to hide email";
pub const TOGGLE_EMAIL: &str = "Toggle account email visibility";

pub const CURSOR_OVERALL: &str = "Overall";
pub const CURSOR_OVERALL_NOTE: &str = "All usage on your plan this billing cycle.";
pub const CURSOR_MODELS: &str = "Cursor Models";
pub const CURSOR_MODELS_NOTE: &str = "Grok, Composer, and Auto use this allowance.";
pub const OTHER_MODELS: &str = "Other Models";
pub const OTHER_MODELS_NOTE: &str =
    "Usage allowance for third-party models such as Claude, GPT, and Gemini.";

pub const CHATGPT_USAGE_URL: &str = "https://chatgpt.com/#settings/Usage";
pub const CHATGPT_USAGE: &str = "View usage in ChatGPT with your connected account.";
pub const MANAGE_USAGE: &str = "Manage usage";

pub const USE: &str = "Use";
pub const USE_RESET: &str = "Use reset";
pub const USING: &str = "Using…";
pub const USING_CREDIT: &str = "Using reset credit…";
pub const REDEEM_TITLE: &str = "Use a reset credit?";
pub const REDEEM_QUESTION: &str = "This redeems one credit on your account and clears the current rate-limit windows. It cannot be undone.";
pub const USE_CREDIT: &str = "Use credit";
pub const CANCEL: &str = "Cancel";

/// What `provider.consumeResetCredit` answers.
pub fn outcome(outcome: &str) -> Option<&'static str> {
    Some(match outcome {
        "reset" => "Reset applied. Your windows have cleared.",
        "nothingToReset" => "Nothing to reset right now.",
        "noCredit" => "No reset credit left.",
        "alreadyRedeemed" => "That credit was already redeemed.",
        _ => return None,
    })
}

pub const REDEEM_FAILED: &str = "Could not use the reset credit.";

pub fn no_accounts(source: &str) -> String {
    format!("{source}: No accounts reported.")
}

pub fn on_environment(provider: &str, environment: &str) -> String {
    format!("{provider} on {environment}")
}

pub fn percent_left(percent: i64) -> String {
    format!("{percent}% left")
}

pub fn left_by_now(percent: i64) -> String {
    format!("{percent}% left by now")
}

pub fn of_pool(percent: i64) -> String {
    format!("+{percent}% of pool")
}

pub fn segment(name: &str, remaining: i64) -> String {
    format!("{name}: {remaining}% left")
}

pub fn window_left(percent: i64) -> String {
    format!("{percent}% of the window left")
}

pub fn credits_banked(count: u64) -> String {
    let credits = if count == 1 { "credit" } else { "credits" };
    format!("{count} reset {credits} banked")
}

pub fn duration(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    let (days, hours, minutes) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Resets {
    Full,
    In,
    Refill,
}

/// `formatResetsIn`
pub fn resets_in(at: i64, now: i64, style: Resets) -> String {
    let left = at - now;
    if left <= 0 {
        return "resets now".to_owned();
    }
    if left < 60_000 {
        return "Resets momentarily".to_owned();
    }
    let duration = duration(left);
    match style {
        Resets::Full => format!("resets in {duration}"),
        Resets::In => format!("in {duration}"),
        Resets::Refill => format!("↻ {duration}"),
    }
}

pub fn option_left(label: &str, count: u64, expires: Option<String>) -> String {
    match expires {
        Some(expires) => format!("{label} · {count} left · expires in {expires}"),
        None => format!("{label} · {count} left"),
    }
}

pub fn option_question(label: &str, description: &str) -> String {
    format!("{label}: {description} This cannot be undone.")
}

pub fn banked(count: u64, expires: Option<String>) -> String {
    match expires {
        _ if count == 0 => "No reset credits banked".to_owned(),
        Some(expires) => format!("{count} banked · expires in {expires}"),
        None => format!("{count} banked"),
    }
}

pub const PRICES_TITLE: &str = "Custom model prices";
pub const PRICES_DESCRIPTION: &str =
    "Prices and mappings apply to all past and future usage on the environments you select.";
pub const APPLY_TO: &str = "Apply to";
pub const ALL_ENVIRONMENTS: &str = "All environments";
pub const UNIT: &str = "USD / million tokens";
pub const CONNECT_FOR_PRICES: &str = "Connect an environment to set model prices.";
pub const SELECT_ENVIRONMENT: &str = "Select an environment to see and change its model prices.";
pub const MODEL_ID: &str = "Model ID";
pub const MAP_TO: &str = "Map to";
pub const ADD_PRICE: &str = "Add model price";
pub const NEW_MODEL_ID: &str = "New model ID";
pub const NEW_MODEL: &str = "new model";
pub const SOME_UNAVAILABLE: &str = "Some environment prices are unavailable.";
pub const NO_PRICES: &str = "No custom prices or mappings. Add a row to set one.";
pub const AFTER_SAVING: &str = "Automatic pricing after saving";
pub const OPTIONAL: &str = "Optional";
pub const INPUT_RATE: &str = "Input rate";
pub const ZERO: &str = "0.00";
pub const UNAVAILABLE: &str = "Unavailable";
pub const MIXED: &str = "Mixed";
pub const NONE: &str = "None";
pub const AUTOMATIC: &str = "Automatic";
pub const UNDO_RESET: &str = "Undo reset";
pub const REMOVE_ROW: &str = "Remove row";
pub const RESET_TO_AUTOMATIC: &str = "Reset to automatic";
pub const PRICES_NOTE: &str = "Blank cache rates use the input price. Enter 0 for free tokens. A mapped model’s usage counts as the model it maps to.";
pub const MIXED_NOTE: &str = "Mixed cells keep each environment’s rate until you edit them.";
pub const SAVED: &str = "Saved";
pub const SAVING: &str = "Saving…";
pub const DISCARD: &str = "Discard changes";
pub const DISCARD_PENDING: &str = "Discard pending changes";
pub const SAVE: &str = "Save changes";
pub const RETRY: &str = "Retry failed saves";

pub const OFFLINE: &str = "Offline";
pub const PRICES_NOT_LOADED: &str = "Prices not loaded";
pub const READ_ONLY: &str = "Read-only access";
pub const ENVIRONMENT_REMOVED: &str = "Environment removed";
pub const UPDATE_SERVER: &str = "Update server to map models";
pub const NOT_SAVED: &str = "Could not save. Try again.";

pub const ENTER_MODEL: &str = "Enter a model ID.";
pub const DIFFERENT_MODEL: &str = "Map to a different model.";
pub const NON_NEGATIVE: &str = "Use non-negative numbers for prices.";
pub const HAS_ROW: &str = "This model already has a row. Edit its prices there.";

pub fn counted_as(model: &str) -> String {
    format!("Counted as {model}")
}

pub fn environments(count: usize) -> String {
    let noun = if count == 1 {
        "environment"
    } else {
        "environments"
    };
    format!("{count} {noun}")
}

pub fn not_saved(error: &str) -> String {
    format!("Not saved · {error}")
}

pub fn changes_apply_to(destination: &str) -> String {
    format!("Changes apply to {destination}")
}

pub fn map_model(model: &str) -> String {
    format!("Map {model} to model")
}

pub fn field_price(field: &str, model: &str) -> String {
    format!("{field} price for {model}")
}

pub fn required(field: &str, target: &str) -> String {
    format!("{field} is required on {target}.")
}

pub fn already_mapped(target: &str) -> String {
    format!("{target} maps this model. Remove it from \"Apply to\" or clear its mapping first.")
}

pub fn cycle(target: &str) -> String {
    format!("Model mappings cannot form a cycle on {target}.")
}
