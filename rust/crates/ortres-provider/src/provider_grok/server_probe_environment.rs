#![allow(dead_code)]

//! Port of `packages/provider-grok/src/server/probeEnvironment.ts`.

use std::collections::HashMap;

/// Suppress probe-time updater consoles on Windows; preserve update settings for other invocations.
///
/// Mirrors `providerProbeEnvironment(environment)` from `packages/shared/src/snapshotProbe.ts`
/// (spread the environment, then `MISE_OFFLINE: "1"`), then adds `GROK_DISABLE_AUTOUPDATER: "1"`.
pub fn grok_probe_environment(environment: &HashMap<String, String>) -> HashMap<String, String> {
    let mut probe_environment = environment.clone();
    probe_environment.insert("MISE_OFFLINE".to_owned(), "1".to_owned());
    probe_environment.insert("GROK_DISABLE_AUTOUPDATER".to_owned(), "1".to_owned());
    probe_environment
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_the_updater_and_puts_mise_offline_in_an_empty_environment() {
        let environment = grok_probe_environment(&HashMap::new());
        assert_eq!(
            environment.get("MISE_OFFLINE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            environment
                .get("GROK_DISABLE_AUTOUPDATER")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(environment.len(), 2);
    }

    #[test]
    fn preserves_existing_entries_but_overrides_probe_only_values() {
        let mut input = HashMap::new();
        input.insert("LANG".to_owned(), "en_US.UTF-8".to_owned());
        input.insert("GROK_DISABLE_AUTOUPDATER".to_owned(), "0".to_owned());
        input.insert("MISE_OFFLINE".to_owned(), "0".to_owned());
        let environment = grok_probe_environment(&input);
        assert_eq!(
            environment.get("LANG").map(String::as_str),
            Some("en_US.UTF-8")
        );
        assert_eq!(
            environment
                .get("GROK_DISABLE_AUTOUPDATER")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            environment.get("MISE_OFFLINE").map(String::as_str),
            Some("1")
        );
        // The caller's environment is not mutated.
        assert_eq!(
            input.get("GROK_DISABLE_AUTOUPDATER").map(String::as_str),
            Some("0")
        );
        assert_eq!(input.len(), 3);
    }
}
