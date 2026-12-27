#![allow(dead_code)]

//! Port of what the server reads from `packages/shared/src/usageLimits.ts`: which hub accounts
//! serve a model, which Antigravity quota meters it, and which used-up window blocks it.

use std::collections::HashSet;

use serde_json::Value;

use crate::date_parse::date_parse;
use crate::server_settings::{
    ServerSettings, is_provider_available, resolve_project_provider_instance_enabled,
};

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The first of `prefixes` that `text` starts with, before a dash.
fn dashed_prefix<'a>(text: &str, prefixes: &[&'a str]) -> Option<&'a str> {
    let starts = |prefix: &&str| {
        text.strip_prefix(*prefix)
            .is_some_and(|rest| rest.starts_with('-'))
    };
    prefixes.iter().copied().find(|prefix| starts(prefix))
}

/// `exhaustedUsageWindow`: the used-up usage window of a `ServerProvider` that blocks `model`, or
/// any used-up window without a model. `now` is in milliseconds since the epoch.
pub fn exhausted_usage_window<'a>(
    provider: Option<&'a Value>,
    now: i64,
    model: Option<&str>,
) -> Option<&'a Value> {
    let provider = provider?;
    let windows = provider.get("usageLimits")?.get("windows")?.as_array()?;
    let id = |window: &'a Value| text(window, "id").unwrap_or_default();
    // A window without the list meters every model.
    let meters = |window: &Value, key: &str, value: &str| {
        let listed = window.get(key).and_then(Value::as_array);
        listed.is_none_or(|listed| listed.iter().any(|entry| entry == value))
    };
    let mut exhausted = windows.iter().filter(|window| {
        let used = window.get("usedPercent").and_then(Value::as_f64);
        let resets_at = text(window, "resetsAt").and_then(date_parse);
        used.unwrap_or(0.0) >= 100.0
            && model.is_none_or(|model| {
                let provider_id = model.split('/').next().unwrap_or_default();
                meters(window, "modelIds", model) && meters(window, "providerIds", provider_id)
            })
            && resets_at.is_none_or(|resets_at| resets_at > now)
    });
    let Some(model) = model else {
        return exhausted.next();
    };
    match text(provider, "driver") {
        Some("cursor") => {
            let exhausted: Vec<&Value> = exhausted.collect();
            let find = |wanted: &str| {
                exhausted
                    .iter()
                    .copied()
                    .find(|window| id(window) == wanted)
            };
            let on_cursor_models = ["auto", "default", "grok", "composer"]
                .iter()
                .any(|prefix| model.starts_with(prefix));
            if on_cursor_models {
                find("autoPercentUsed")?;
            }
            find("apiPercentUsed")
        }
        Some("antigravity") => {
            let family = dashed_prefix(model, &["gemini", "claude", "gpt"]);
            exhausted.find(|window| {
                let pool = dashed_prefix(id(window), &["gemini", "claude", "gpt", "3p"]);
                match (pool, family) {
                    (None, _) | (_, None) => true,
                    (Some("3p"), Some(family)) => family == "claude" || family == "gpt",
                    (Some(pool), Some(family)) => pool == family,
                }
            })
        }
        Some("codex") => {
            // Seat-based plans spend credits only past their plan windows, so the credit cap
            // blocks only plans without them.
            let has_plan_windows = windows
                .iter()
                .any(|window| matches!(id(window), "primary" | "secondary"));
            exhausted.find(|window| id(window) != "individual" || !has_plan_windows)
        }
        Some("opencode") => exhausted
            .find(|window| !id(window).starts_with("go_") || model.starts_with("opencode-go/")),
        _ => exhausted.next(),
    }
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

/// What `resolveNewThreadModelSelection` reads. Selections are `ModelSelection` contract JSON.
pub struct NewThreadModelInput<'a> {
    pub default_selection: Option<&'a Value>,
    pub explicit_selection: Option<&'a Value>,
    pub fallback_selection: Option<&'a Value>,
    pub providers: &'a [Value],
    pub now: i64,
    pub settings: Option<&'a ServerSettings>,
    pub project_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewThreadModelSelection<'a> {
    pub selection: Option<&'a Value>,
    /// The provider passed over, and when its window resets.
    pub fallback: Option<(&'a Value, Option<&'a str>)>,
}

/// `resolveNewThreadModelSelection`: the default model, or the fallback while the default's usage
/// window is used up.
pub fn resolve_new_thread_model_selection(
    input: NewThreadModelInput<'_>,
) -> NewThreadModelSelection<'_> {
    let selection = input.explicit_selection.or(input.default_selection);
    let unchanged = NewThreadModelSelection {
        selection,
        fallback: None,
    };
    let (None, Some(chosen), Some(other)) = (
        input.explicit_selection,
        selection,
        input.fallback_selection,
    ) else {
        return unchanged;
    };
    let find = |selection: &Value| {
        let id = text(selection, "instanceId");
        (input.providers.iter()).find(|entry| text(entry, "instanceId") == id)
    };
    let provider = find(chosen);
    let window = exhausted_usage_window(provider, input.now, text(chosen, "model"));
    let (Some(provider), Some(window), Some(fallback)) = (provider, window, find(other)) else {
        return unchanged;
    };
    let is = |key: &str| fallback.get(key).and_then(Value::as_bool) == Some(true);
    let unauthenticated =
        fallback.get("auth").and_then(|auth| text(auth, "status")) == Some("unauthenticated");
    let disabled = input.settings.is_some_and(|settings| {
        let instance = text(fallback, "instanceId").unwrap_or_default();
        !resolve_project_provider_instance_enabled(settings, input.project_id, instance)
    });
    if !is("enabled")
        || !is("installed")
        || unauthenticated
        || !is_provider_available(fallback)
        || exhausted_usage_window(Some(fallback), input.now, text(other, "model")).is_some()
        || disabled
    {
        return unchanged;
    }
    NewThreadModelSelection {
        selection: Some(other),
        fallback: Some((provider, text(window, "resetsAt"))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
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

    /// `Date.parse("2026-09-03T12:00:00.000Z")`.
    const NOW: i64 = 1_788_436_800_000;

    /// A provider whose windows with these ids are used up until two hours after `NOW`.
    fn exhausted(driver: &str, ids: &[&str], extra: &Value) -> Value {
        let windows: Vec<Value> = ids
            .iter()
            .map(|id| {
                let mut window = json!({
                    "id": id,
                    "kind": "session",
                    "label": "Session",
                    "usedPercent": 100,
                    "windowDurationMins": 300,
                    "resetsAt": "2026-09-03T14:00:00.000Z",
                });
                for (key, value) in extra.as_object().into_iter().flatten() {
                    window[key] = value.clone();
                }
                window
            })
            .collect();
        json!({ "driver": driver, "usageLimits": { "windows": windows } })
    }

    // packages/shared/src/usageLimits.test.ts:118
    #[test]
    fn treats_an_unknown_reset_as_exhausted() {
        let invalid = exhausted("codex", &["five_hour"], &json!({ "resetsAt": "invalid" }));
        let missing = json!({
            "driver": "codex",
            "usageLimits": { "windows": [{ "id": "five_hour", "usedPercent": 100 }] },
        });
        for provider in [invalid, missing] {
            assert!(exhausted_usage_window(Some(&provider), NOW, None).is_some());
        }
    }

    #[test]
    fn a_window_blocks_only_while_it_is_used_up() {
        let provider = exhausted("codex", &["five_hour"], &json!({}));
        fn blocks(provider: &Value, now: i64) -> Option<&Value> {
            exhausted_usage_window(Some(provider), now, None)
        }
        let resets_at = NOW + 2 * 3_600_000;
        assert_eq!(
            blocks(&provider, NOW),
            Some(&provider["usageLimits"]["windows"][0])
        );
        assert!(blocks(&provider, resets_at - 1).is_some());
        assert!(blocks(&provider, resets_at).is_none());
        let part = exhausted("codex", &["five_hour"], &json!({ "usedPercent": 99.9 }));
        assert!(blocks(&part, NOW).is_none());
        assert!(blocks(&json!({ "driver": "codex" }), NOW).is_none());
        assert!(exhausted_usage_window(None, NOW, None).is_none());
    }

    // packages/shared/src/usageLimits.test.ts:59.
    #[test]
    fn new_threads_fall_back_while_the_default_is_used_up() {
        let selection = json!({ "instanceId": "codex", "model": "gpt-6.1-sol" });
        let fallback = json!({ "instanceId": "claude", "model": "claude-fable-5-1" });
        let usage = json!({
            "checkedAt": "2026-09-03T11:00:00.000Z",
            "windows": [{
                "id": "five_hour", "kind": "session", "label": "Session", "usedPercent": 100,
                "windowDurationMins": 300, "resetsAt": "2026-09-03T14:00:00.000Z",
            }],
        });
        let provider = |instance: &str, driver: &str| {
            json!({
                "instanceId": instance, "driver": driver, "enabled": true, "installed": true,
                "auth": { "status": "authenticated" },
            })
        };
        let mut limited = provider("codex", "codex");
        limited["usageLimits"] = usage.clone();
        let available = provider("claude", "claudeAgent");
        let now = date_parse("2026-09-03T12:00:00.000Z").unwrap();
        let later = date_parse("2026-09-04T00:00:00Z").unwrap();
        let providers = [limited.clone(), available.clone()];
        let off = json!({ "providerInstances": {
            "claude": { "driver": "claudeAgent", "enabled": false, "config": {} },
        } });
        let off = off.as_object().unwrap();
        let resolve = |explicit, default, other, now, settings| {
            resolve_new_thread_model_selection(NewThreadModelInput {
                default_selection: default,
                explicit_selection: explicit,
                fallback_selection: other,
                providers: &providers,
                now,
                settings,
                project_id: None,
            })
            .selection
            .cloned()
        };
        let (chosen, other) = (Some(&selection), Some(&fallback));
        assert_eq!(resolve(None, chosen, other, now, None), other.cloned());
        assert_eq!(resolve(chosen, chosen, other, now, None), chosen.cloned());
        assert_eq!(resolve(None, None, other, now, None), None);
        assert_eq!(resolve(None, chosen, None, now, None), chosen.cloned());
        assert_eq!(resolve(None, chosen, other, later, None), chosen.cloned());
        assert_eq!(
            resolve(None, chosen, other, now, Some(off)),
            chosen.cloned()
        );

        for (key, value) in [
            ("enabled", json!(false)),
            ("installed", json!(false)),
            ("auth", json!({ "status": "unauthenticated" })),
            ("availability", json!("unavailable")),
            ("usageLimits", usage.clone()),
        ] {
            let mut unusable = available.clone();
            unusable[key] = value;
            let providers = [limited.clone(), unusable];
            let resolved = resolve_new_thread_model_selection(NewThreadModelInput {
                default_selection: chosen,
                explicit_selection: None,
                fallback_selection: other,
                providers: &providers,
                now,
                settings: None,
                project_id: None,
            });
            assert_eq!(resolved.selection, chosen, "{key}");
        }
    }

    // packages/shared/src/usageLimits.test.ts:131.
    #[test]
    fn matches_pools_to_models() {
        let every = json!({});
        let limited = json!({ "modelIds": ["opencode/limited"] });
        let second = json!({ "modelIds": ["opencode/limited", "opencode/second"] });
        let none = json!({ "modelIds": [] });
        let custom = json!({ "providerIds": ["opencode", "console-custom"] });
        let no_provider = json!({ "providerIds": [] });
        for (driver, ids, model, expected, extra) in [
            (
                "cursor",
                &["autoPercentUsed"][..],
                "claude-opus-5-5",
                false,
                &every,
            ),
            (
                "cursor",
                &["autoPercentUsed"],
                "composer-2.5",
                false,
                &every,
            ),
            (
                "cursor",
                &["autoPercentUsed", "apiPercentUsed"],
                "composer-2.5",
                true,
                &every,
            ),
            (
                "antigravity",
                &["gemini-weekly"],
                "claude-opus-5-5",
                false,
                &every,
            ),
            (
                "antigravity",
                &["3p-weekly"],
                "claude-opus-5-5",
                true,
                &every,
            ),
            (
                "antigravity",
                &["gemini-weekly"],
                "antigravity-default",
                true,
                &every,
            ),
            ("codex", &["individual"], "gpt-5.5", true, &every),
            (
                "opencode",
                &["go_weekly"],
                "opencode/big-pickle",
                false,
                &every,
            ),
            (
                "opencode",
                &["go_weekly"],
                "opencode-go/big-pickle",
                true,
                &every,
            ),
            (
                "opencode",
                &["budget_model"],
                "opencode/other",
                false,
                &limited,
            ),
            (
                "opencode",
                &["budget_model"],
                "opencode/limited",
                true,
                &limited,
            ),
            ("opencode", &["budget_set"], "other/model", false, &second),
            (
                "opencode",
                &["budget_set"],
                "opencode/second",
                true,
                &second,
            ),
            (
                "opencode",
                &["budget_empty"],
                "opencode/other",
                false,
                &none,
            ),
            (
                "opencode",
                &["budget_all"],
                "anthropic/claude",
                false,
                &custom,
            ),
            (
                "opencode",
                &["budget_all"],
                "opencode-go/model",
                false,
                &custom,
            ),
            ("opencode", &["budget_all"], "opencode/model", true, &custom),
            (
                "opencode",
                &["budget_all"],
                "console-custom/model",
                true,
                &custom,
            ),
            (
                "opencode",
                &["budget_all"],
                "opencode/model",
                false,
                &no_provider,
            ),
        ] {
            let provider = exhausted(driver, ids, extra);
            let window = exhausted_usage_window(Some(&provider), NOW, Some(model));
            assert_eq!(window.is_some(), expected, "{driver} {ids:?} {model}");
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
