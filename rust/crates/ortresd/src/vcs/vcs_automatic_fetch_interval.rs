#![allow(dead_code)]

//! Ported from `apps/server/src/vcs/VcsAutomaticFetchInterval.ts`.

use ortres_shared::background_activity_settings::{
    DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL, ServerSettings,
    resolve_server_background_activity_settings,
};

/// `VcsAutomaticFetchInterval` (`Context.Reference<Effect<Duration>>` in
/// TypeScript): the automatic Git fetch interval in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VcsAutomaticFetchInterval {
    pub automatic_git_fetch_interval: f64,
}

impl VcsAutomaticFetchInterval {
    /// The reference's `defaultValue`: `Effect.succeed(DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL)`.
    pub fn default_value() -> Self {
        Self {
            automatic_git_fetch_interval: DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
        }
    }
}

/// `layer`: resolves the interval from `ServerSettingsService.getSettings`,
/// falling back to the default value when the settings cannot be read.
pub fn layer<E>(get_settings: Result<ServerSettings, E>) -> VcsAutomaticFetchInterval {
    match get_settings {
        Ok(settings) => VcsAutomaticFetchInterval {
            automatic_git_fetch_interval: resolve_server_background_activity_settings(&settings)
                .automatic_git_fetch_interval,
        },
        Err(_) => VcsAutomaticFetchInterval::default_value(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use ortres_shared::background_activity_settings::{
        BackgroundActivityOverrides, BackgroundActivityProfile, BackgroundActivityProfileSelection,
        BackgroundActivitySettings, DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
    };
    use pretty_assertions::assert_eq;

    fn custom_settings(overrides: BackgroundActivityOverrides) -> ServerSettings {
        ServerSettings {
            background_activity: BackgroundActivitySettings {
                schema_version: 1,
                profile: BackgroundActivityProfileSelection::Custom,
                base_profile: None,
                overrides,
            },
            background_activity_profile: BackgroundActivityProfile::Balanced,
            automatic_git_fetch_interval: DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
            provider_health_refresh_interval: DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        }
    }

    #[test]
    fn default_value_is_the_default_automatic_git_fetch_interval() {
        assert_eq!(
            VcsAutomaticFetchInterval::default_value().automatic_git_fetch_interval,
            30_000.0
        );
    }

    #[test]
    fn layer_resolves_the_interval_from_settings() {
        let settings = custom_settings(BackgroundActivityOverrides {
            automatic_git_fetch_interval: Some(60_000.0),
            ..BackgroundActivityOverrides::default()
        });

        let interval = layer(Ok::<_, ()>(settings));
        assert_eq!(interval.automatic_git_fetch_interval, 60_000.0);
    }

    #[test]
    fn layer_falls_back_to_the_default_when_settings_fail() {
        let interval = layer(Err::<ServerSettings, &str>("settings failed"));
        assert_eq!(
            interval.automatic_git_fetch_interval,
            DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL
        );
    }
}
