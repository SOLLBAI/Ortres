#![allow(dead_code)]

//! Port of what the server reads from `packages/shared/src/usageLimits.ts`: which hub accounts
//! serve a model, and which Antigravity quota meters it.

use std::collections::HashSet;

use serde_json::Value;

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `antigravityQuotaFamily`. Antigravity meters Gemini Argon, Gemini Carbon, other Gemini, and
/// Claude/GPT models apart.
fn antigravity_quota_family(id: &str) -> &'static str {
    if !id.starts_with("gemini") {
        "shared"
    } else if id.contains("argon") {
        "argon"
    } else if id.contains("carbon") {
        "carbon"
    } else {
        "gemini"
    }
}

/// `antigravityWindowLimitsModel`: each Antigravity quota blocks only the models it meters.
pub fn antigravity_window_limits_model(window_id: &str, model: Option<&str>) -> bool {
    // A hub can prefix model ids, such as "ag/gemini-3.1-pro".
    let base = model.map(|model| model.rsplit_once('/').map_or(model, |(_, base)| base));
    // An alias such as "fast" may route to either quota, so both hold it back.
    let known = base.filter(|base| {
        ["gemini", "claude", "gpt"]
            .iter()
            .any(|family| base.starts_with(family))
    });
    known.is_none_or(|base| antigravity_quota_family(window_id) == antigravity_quota_family(base))
}

fn accounts(source: &Value) -> &[Value] {
    let accounts = source.get("accounts").and_then(Value::as_array);
    accounts.map_or(&[], Vec::as_slice)
}

fn models(account: &Value) -> Option<&[Value]> {
    let models = account.get("models")?.as_array()?;
    Some(models.as_slice())
}

fn lists(account: &Value, model: &str) -> bool {
    models(account).is_some_and(|models| models.iter().any(|listed| listed == model))
}

/// `full.replace(/\([^)]*\)$/, "")`.
fn without_thinking_suffix(model: &str) -> &str {
    let Some(suffixed) = model.strip_suffix(')') else {
        return model;
    };
    // The match starts at the first "(" that no other ")" follows.
    let after_close = suffixed.rfind(')').map_or(0, |index| index + 1);
    match suffixed[after_close..].find('(') {
        Some(open) => &model[..after_close + open],
        None => model,
    }
}

/// `hubRoutes`: the hub accounts that serve a model, which are those that list it, else every
/// account of the driver.
pub fn hub_routes(
    sources: &[Value],
    driver: &str,
    model: Option<&str>,
) -> impl Fn(&Value) -> bool + use<> {
    // Claude Code's 1M-context suffix is not part of the model id a hub routes.
    let full = model.map(|model| match model.len().checked_sub("[1m]".len()) {
        Some(at) if model.is_char_boundary(at) && model[at..].eq_ignore_ascii_case("[1m]") => {
            &model[..at]
        }
        _ => model,
    });
    // The hub routes a thinking suffix such as "gpt-5.2(high)" by its base model when one lists
    // it.
    let base = full.map(without_thinking_suffix);
    let is_listed = |model: &str| {
        let mut accounts = sources.iter().flat_map(accounts);
        accounts.any(|account| lists(account, model))
    };
    let slug = if base.is_some_and(is_listed) {
        base
    } else {
        full
    };
    let slug = slug.map(str::to_owned);
    let serving: HashSet<String> = sources
        .iter()
        .flat_map(accounts)
        .filter(|account| slug.as_deref().is_some_and(|slug| lists(account, slug)))
        .filter_map(|account| text(account, "driver").map(str::to_owned))
        .collect();
    let driver = driver.to_owned();
    move |account| {
        let own = text(account, "driver") == Some(driver.as_str());
        let models = models(account);
        // Model ids such as "opus" are aliases no hub lists, so no listing falls back to the
        // driver.
        if serving.is_empty() {
            return own && models.is_none_or(|models| !models.is_empty());
        }
        // An account whose model list was unreadable may serve the model too.
        match models {
            Some(_) => slug.as_deref().is_some_and(|slug| lists(account, slug)),
            None => own || text(account, "driver").is_some_and(|driver| serving.contains(driver)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn meters_each_antigravity_family_apart() {
        for (window, model, expected) in [
            ("3p-5h", None, true),
            ("gemini-5h", Some("fast"), true),
            ("3p-5h", Some("claude-opus-4-6"), true),
            ("gemini-5h", Some("claude-opus-4-6"), false),
            ("gemini-5h", Some("ag/gemini-3.1-pro"), true),
            ("gemini-5h", Some("gemini-4-argon"), false),
            ("gemini-argon-5h", Some("gemini-4-argon"), true),
            ("gemini-carbon-weekly", Some("gemini-4-carbon"), true),
        ] {
            assert_eq!(
                antigravity_window_limits_model(window, model),
                expected,
                "{window} {model:?}"
            );
        }
    }

    #[test]
    fn drops_only_a_closing_thinking_suffix() {
        assert_eq!(without_thinking_suffix("gpt-5.2(high)"), "gpt-5.2");
        assert_eq!(without_thinking_suffix("a(b)c(d(e)"), "a(b)c");
        assert_eq!(without_thinking_suffix("a(b)c"), "a(b)c");
        assert_eq!(without_thinking_suffix("a)"), "a)");
    }

    #[test]
    fn routes_by_listing_then_by_driver() {
        let codex = json!({ "driver": "codex", "models": ["gpt-5.2"] });
        let claude = json!({ "driver": "claudeAgent", "models": ["claude-sonnet-4-6"] });
        let unread = json!({ "driver": "claudeAgent" });
        let empty = json!({ "driver": "claudeAgent", "models": [] });
        let all = [&codex, &claude, &unread, &empty];
        let sources = [json!({ "accounts": all })];
        let served = |model: Option<&str>| {
            let routes = hub_routes(&sources, "claudeAgent", model);
            all.map(routes)
        };
        assert_eq!(
            served(Some("claude-sonnet-4-6[1M]")),
            [false, true, true, false]
        );
        assert_eq!(served(Some("gpt-5.2(high)")), [true, false, true, false]);
        assert_eq!(served(Some("opus")), [false, true, true, false]);
        assert_eq!(served(None), [false, true, true, false]);
    }
}
