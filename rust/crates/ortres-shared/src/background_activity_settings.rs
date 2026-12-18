#![allow(dead_code)]

//! Background activity settings and presets, ported from
//! `packages/shared/src/backgroundActivitySettings.ts`.

/// `BackgroundActivityProfile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackgroundActivityProfile {
    Balanced,
    Performance,
    BatterySaver,
}

/// `BackgroundActivityProfileSelection` (a profile plus `custom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackgroundActivityProfileSelection {
    Balanced,
    Performance,
    BatterySaver,
    Custom,
}

pub const DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL: f64 = 30_000.0;
pub const DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL: f64 = 300_000.0;
pub const DEFAULT_BACKGROUND_ACTIVITY_PROFILE: BackgroundActivityProfile =
    BackgroundActivityProfile::Balanced;

/// `ResolvedBackgroundActivitySettings`; durations are milliseconds (Effect `Duration.toMillis`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedBackgroundActivitySettings {
    pub profile: BackgroundActivityProfile,
    pub automatic_git_fetch_interval: f64,
    pub provider_health_refresh_interval: f64,
    pub host_power_monitor_active_interval: f64,
    pub host_power_monitor_idle_interval: f64,
    pub pause_when_host_locked: bool,
    pub pause_when_host_low_power: bool,
    pub pause_when_client_low_power: bool,
    pub pause_when_on_battery: bool,
}

/// `BackgroundActivityOverrides`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BackgroundActivityOverrides {
    pub automatic_git_fetch_interval: Option<f64>,
    pub provider_health_refresh_interval: Option<f64>,
    pub host_power_monitor_active_interval: Option<f64>,
    pub host_power_monitor_idle_interval: Option<f64>,
    pub pause_when_host_locked: Option<bool>,
    pub pause_when_host_low_power: Option<bool>,
    pub pause_when_client_low_power: Option<bool>,
    pub pause_when_on_battery: Option<bool>,
}

/// `BackgroundActivitySettings`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackgroundActivitySettings {
    pub schema_version: i64,
    pub profile: BackgroundActivityProfileSelection,
    pub base_profile: Option<BackgroundActivityProfile>,
    pub overrides: BackgroundActivityOverrides,
}

/// The fields of `ServerSettings` these helpers read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ServerSettings {
    pub background_activity: BackgroundActivitySettings,
    pub background_activity_profile: BackgroundActivityProfile,
    pub automatic_git_fetch_interval: f64,
    pub provider_health_refresh_interval: f64,
}

/// `PRESET_SETTINGS`.
pub const PRESET_SETTINGS: [(
    BackgroundActivityProfile,
    ResolvedBackgroundActivitySettings,
); 3] = [
    (
        BackgroundActivityProfile::Performance,
        ResolvedBackgroundActivitySettings {
            profile: BackgroundActivityProfile::Performance,
            automatic_git_fetch_interval: 15_000.0,
            provider_health_refresh_interval: 60_000.0,
            host_power_monitor_active_interval: 30_000.0,
            host_power_monitor_idle_interval: 120_000.0,
            pause_when_host_locked: true,
            pause_when_host_low_power: false,
            pause_when_client_low_power: false,
            pause_when_on_battery: false,
        },
    ),
    (
        BackgroundActivityProfile::Balanced,
        ResolvedBackgroundActivitySettings {
            profile: BackgroundActivityProfile::Balanced,
            automatic_git_fetch_interval: DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
            provider_health_refresh_interval: DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
            host_power_monitor_active_interval: 30_000.0,
            host_power_monitor_idle_interval: 300_000.0,
            pause_when_host_locked: true,
            pause_when_host_low_power: true,
            pause_when_client_low_power: true,
            pause_when_on_battery: false,
        },
    ),
    (
        BackgroundActivityProfile::BatterySaver,
        ResolvedBackgroundActivitySettings {
            profile: BackgroundActivityProfile::BatterySaver,
            automatic_git_fetch_interval: 0.0,
            provider_health_refresh_interval: 900_000.0,
            host_power_monitor_active_interval: 60_000.0,
            host_power_monitor_idle_interval: 600_000.0,
            pause_when_host_locked: true,
            pause_when_host_low_power: true,
            pause_when_client_low_power: true,
            pause_when_on_battery: true,
        },
    ),
];

fn empty_overrides() -> BackgroundActivityOverrides {
    BackgroundActivityOverrides {
        automatic_git_fetch_interval: None,
        provider_health_refresh_interval: None,
        host_power_monitor_active_interval: None,
        host_power_monitor_idle_interval: None,
        pause_when_host_locked: None,
        pause_when_host_low_power: None,
        pause_when_client_low_power: None,
        pause_when_on_battery: None,
    }
}

fn empty_settings(profile: BackgroundActivityProfileSelection) -> BackgroundActivitySettings {
    BackgroundActivitySettings {
        schema_version: 1,
        profile,
        base_profile: None,
        overrides: empty_overrides(),
    }
}

fn preset_settings(
    profile: BackgroundActivityProfile,
) -> &'static ResolvedBackgroundActivitySettings {
    PRESET_SETTINGS
        .iter()
        .find(|(candidate, _)| *candidate == profile)
        .map(|(_, settings)| settings)
        .unwrap_or(&PRESET_SETTINGS[1].1)
}

fn profile_of_selection(
    profile: BackgroundActivityProfileSelection,
) -> Option<BackgroundActivityProfile> {
    match profile {
        BackgroundActivityProfileSelection::Balanced => Some(BackgroundActivityProfile::Balanced),
        BackgroundActivityProfileSelection::Performance => {
            Some(BackgroundActivityProfile::Performance)
        }
        BackgroundActivityProfileSelection::BatterySaver => {
            Some(BackgroundActivityProfile::BatterySaver)
        }
        BackgroundActivityProfileSelection::Custom => None,
    }
}

fn selection_of_profile(profile: BackgroundActivityProfile) -> BackgroundActivityProfileSelection {
    match profile {
        BackgroundActivityProfile::Balanced => BackgroundActivityProfileSelection::Balanced,
        BackgroundActivityProfile::Performance => BackgroundActivityProfileSelection::Performance,
        BackgroundActivityProfile::BatterySaver => BackgroundActivityProfileSelection::BatterySaver,
    }
}

/// `getBackgroundActivityPresetSettings`.
pub fn get_background_activity_preset_settings(
    profile: BackgroundActivityProfile,
) -> ResolvedBackgroundActivitySettings {
    *preset_settings(profile)
}

/// `getBackgroundActivityBaseProfile`.
pub fn get_background_activity_base_profile(
    background_activity: &BackgroundActivitySettings,
) -> BackgroundActivityProfile {
    if background_activity.profile == BackgroundActivityProfileSelection::Custom {
        return background_activity
            .base_profile
            .unwrap_or(DEFAULT_BACKGROUND_ACTIVITY_PROFILE);
    }
    profile_of_selection(background_activity.profile).unwrap_or(DEFAULT_BACKGROUND_ACTIVITY_PROFILE)
}

/// `resolveBackgroundActivitySettings`.
pub fn resolve_background_activity_settings(
    background_activity: &BackgroundActivitySettings,
) -> ResolvedBackgroundActivitySettings {
    let base_profile = get_background_activity_base_profile(background_activity);
    let preset = preset_settings(base_profile);
    let overrides = if background_activity.profile == BackgroundActivityProfileSelection::Custom {
        background_activity.overrides
    } else {
        empty_overrides()
    };
    ResolvedBackgroundActivitySettings {
        profile: base_profile,
        automatic_git_fetch_interval: overrides
            .automatic_git_fetch_interval
            .unwrap_or(preset.automatic_git_fetch_interval),
        provider_health_refresh_interval: overrides
            .provider_health_refresh_interval
            .unwrap_or(preset.provider_health_refresh_interval),
        host_power_monitor_active_interval: overrides
            .host_power_monitor_active_interval
            .unwrap_or(preset.host_power_monitor_active_interval),
        host_power_monitor_idle_interval: overrides
            .host_power_monitor_idle_interval
            .unwrap_or(preset.host_power_monitor_idle_interval),
        pause_when_host_locked: overrides
            .pause_when_host_locked
            .unwrap_or(preset.pause_when_host_locked),
        pause_when_host_low_power: overrides
            .pause_when_host_low_power
            .unwrap_or(preset.pause_when_host_low_power),
        pause_when_client_low_power: overrides
            .pause_when_client_low_power
            .unwrap_or(preset.pause_when_client_low_power),
        pause_when_on_battery: overrides
            .pause_when_on_battery
            .unwrap_or(preset.pause_when_on_battery),
    }
}

/// `durationsEqual` (durations are milliseconds).
pub fn durations_equal(a: f64, b: f64) -> bool {
    a == b
}

/// `resolvedSettingsEqual` (does not compare `profile`).
pub fn resolved_settings_equal(
    a: &ResolvedBackgroundActivitySettings,
    b: &ResolvedBackgroundActivitySettings,
) -> bool {
    durations_equal(
        a.automatic_git_fetch_interval,
        b.automatic_git_fetch_interval,
    ) && durations_equal(
        a.provider_health_refresh_interval,
        b.provider_health_refresh_interval,
    ) && durations_equal(
        a.host_power_monitor_active_interval,
        b.host_power_monitor_active_interval,
    ) && durations_equal(
        a.host_power_monitor_idle_interval,
        b.host_power_monitor_idle_interval,
    ) && a.pause_when_host_locked == b.pause_when_host_locked
        && a.pause_when_host_low_power == b.pause_when_host_low_power
        && a.pause_when_client_low_power == b.pause_when_client_low_power
        && a.pause_when_on_battery == b.pause_when_on_battery
}

/// `normalizeBackgroundActivitySettings`.
pub fn normalize_background_activity_settings(
    background_activity: &BackgroundActivitySettings,
) -> BackgroundActivitySettings {
    if background_activity.profile != BackgroundActivityProfileSelection::Custom {
        return empty_settings(background_activity.profile);
    }

    let resolved = resolve_background_activity_settings(background_activity);
    let profiles = [
        get_background_activity_base_profile(background_activity),
        BackgroundActivityProfile::Balanced,
        BackgroundActivityProfile::Performance,
        BackgroundActivityProfile::BatterySaver,
    ];
    for profile in profiles {
        if resolved_settings_equal(&resolved, preset_settings(profile)) {
            return empty_settings(selection_of_profile(profile));
        }
    }

    let base_profile = get_background_activity_base_profile(background_activity);
    let preset = preset_settings(base_profile);
    let overrides = BackgroundActivityOverrides {
        automatic_git_fetch_interval: (!durations_equal(
            resolved.automatic_git_fetch_interval,
            preset.automatic_git_fetch_interval,
        ))
        .then_some(resolved.automatic_git_fetch_interval),
        provider_health_refresh_interval: (!durations_equal(
            resolved.provider_health_refresh_interval,
            preset.provider_health_refresh_interval,
        ))
        .then_some(resolved.provider_health_refresh_interval),
        host_power_monitor_active_interval: (!durations_equal(
            resolved.host_power_monitor_active_interval,
            preset.host_power_monitor_active_interval,
        ))
        .then_some(resolved.host_power_monitor_active_interval),
        host_power_monitor_idle_interval: (!durations_equal(
            resolved.host_power_monitor_idle_interval,
            preset.host_power_monitor_idle_interval,
        ))
        .then_some(resolved.host_power_monitor_idle_interval),
        pause_when_host_locked: (resolved.pause_when_host_locked != preset.pause_when_host_locked)
            .then_some(resolved.pause_when_host_locked),
        pause_when_host_low_power: (resolved.pause_when_host_low_power
            != preset.pause_when_host_low_power)
            .then_some(resolved.pause_when_host_low_power),
        pause_when_client_low_power: (resolved.pause_when_client_low_power
            != preset.pause_when_client_low_power)
            .then_some(resolved.pause_when_client_low_power),
        pause_when_on_battery: (resolved.pause_when_on_battery != preset.pause_when_on_battery)
            .then_some(resolved.pause_when_on_battery),
    };

    BackgroundActivitySettings {
        schema_version: 1,
        profile: BackgroundActivityProfileSelection::Custom,
        base_profile: Some(base_profile),
        overrides,
    }
}

fn overrides_empty(overrides: &BackgroundActivityOverrides) -> bool {
    overrides.automatic_git_fetch_interval.is_none()
        && overrides.provider_health_refresh_interval.is_none()
        && overrides.host_power_monitor_active_interval.is_none()
        && overrides.host_power_monitor_idle_interval.is_none()
        && overrides.pause_when_host_locked.is_none()
        && overrides.pause_when_host_low_power.is_none()
        && overrides.pause_when_client_low_power.is_none()
        && overrides.pause_when_on_battery.is_none()
}

/// `resolveServerBackgroundActivitySettings`.
pub fn resolve_server_background_activity_settings(
    settings: &ServerSettings,
) -> ResolvedBackgroundActivitySettings {
    let default_background_activity = empty_settings(BackgroundActivityProfileSelection::Balanced);
    let background_activity_is_default = settings.background_activity.profile
        == default_background_activity.profile
        && settings.background_activity.base_profile.is_none()
        && overrides_empty(&settings.background_activity.overrides);
    let legacy_profile = settings.background_activity_profile;
    let has_legacy_overrides = legacy_profile != DEFAULT_BACKGROUND_ACTIVITY_PROFILE
        || settings.automatic_git_fetch_interval != DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL
        || settings.provider_health_refresh_interval != DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL;
    if background_activity_is_default && has_legacy_overrides {
        let legacy_preset = get_background_activity_preset_settings(legacy_profile);
        let matches_preset = settings.automatic_git_fetch_interval
            == legacy_preset.automatic_git_fetch_interval
            && settings.provider_health_refresh_interval
                == legacy_preset.provider_health_refresh_interval;
        return resolve_background_activity_settings(&BackgroundActivitySettings {
            schema_version: 1,
            profile: if matches_preset {
                selection_of_profile(legacy_profile)
            } else {
                BackgroundActivityProfileSelection::Custom
            },
            base_profile: Some(legacy_profile),
            overrides: BackgroundActivityOverrides {
                automatic_git_fetch_interval: (settings.automatic_git_fetch_interval
                    != legacy_preset.automatic_git_fetch_interval)
                    .then_some(settings.automatic_git_fetch_interval),
                provider_health_refresh_interval: (settings.provider_health_refresh_interval
                    != legacy_preset.provider_health_refresh_interval)
                    .then_some(settings.provider_health_refresh_interval),
                ..empty_overrides()
            },
        });
    }
    resolve_background_activity_settings(&settings.background_activity)
}

/// `normalizeServerBackgroundActivitySettings`.
pub fn normalize_server_background_activity_settings(
    settings: &ServerSettings,
) -> BackgroundActivitySettings {
    let resolved = resolve_server_background_activity_settings(settings);
    normalize_background_activity_settings(&BackgroundActivitySettings {
        schema_version: 1,
        profile: BackgroundActivityProfileSelection::Custom,
        base_profile: Some(resolved.profile),
        overrides: BackgroundActivityOverrides {
            automatic_git_fetch_interval: Some(resolved.automatic_git_fetch_interval),
            provider_health_refresh_interval: Some(resolved.provider_health_refresh_interval),
            host_power_monitor_active_interval: Some(resolved.host_power_monitor_active_interval),
            host_power_monitor_idle_interval: Some(resolved.host_power_monitor_idle_interval),
            pause_when_host_locked: Some(resolved.pause_when_host_locked),
            pause_when_host_low_power: Some(resolved.pause_when_host_low_power),
            pause_when_client_low_power: Some(resolved.pause_when_client_low_power),
            pause_when_on_battery: Some(resolved.pause_when_on_battery),
        },
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn base_settings(profile: BackgroundActivityProfileSelection) -> BackgroundActivitySettings {
        empty_settings(profile)
    }

    fn server_settings(
        background_activity: BackgroundActivitySettings,
        legacy_profile: BackgroundActivityProfile,
        automatic_git_fetch_interval: f64,
        provider_health_refresh_interval: f64,
    ) -> ServerSettings {
        ServerSettings {
            background_activity,
            background_activity_profile: legacy_profile,
            automatic_git_fetch_interval,
            provider_health_refresh_interval,
        }
    }

    fn defaults_server_settings() -> ServerSettings {
        server_settings(
            base_settings(BackgroundActivityProfileSelection::Balanced),
            DEFAULT_BACKGROUND_ACTIVITY_PROFILE,
            DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
            DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        )
    }

    #[test]
    fn preset_settings_cover_all_three_profiles() {
        assert_eq!(
            get_background_activity_preset_settings(BackgroundActivityProfile::Performance),
            ResolvedBackgroundActivitySettings {
                profile: BackgroundActivityProfile::Performance,
                automatic_git_fetch_interval: 15_000.0,
                provider_health_refresh_interval: 60_000.0,
                host_power_monitor_active_interval: 30_000.0,
                host_power_monitor_idle_interval: 120_000.0,
                pause_when_host_locked: true,
                pause_when_host_low_power: false,
                pause_when_client_low_power: false,
                pause_when_on_battery: false,
            }
        );
        assert_eq!(
            get_background_activity_preset_settings(BackgroundActivityProfile::Balanced),
            ResolvedBackgroundActivitySettings {
                profile: BackgroundActivityProfile::Balanced,
                automatic_git_fetch_interval: 30_000.0,
                provider_health_refresh_interval: 300_000.0,
                host_power_monitor_active_interval: 30_000.0,
                host_power_monitor_idle_interval: 300_000.0,
                pause_when_host_locked: true,
                pause_when_host_low_power: true,
                pause_when_client_low_power: true,
                pause_when_on_battery: false,
            }
        );
        assert_eq!(
            get_background_activity_preset_settings(BackgroundActivityProfile::BatterySaver),
            ResolvedBackgroundActivitySettings {
                profile: BackgroundActivityProfile::BatterySaver,
                automatic_git_fetch_interval: 0.0,
                provider_health_refresh_interval: 900_000.0,
                host_power_monitor_active_interval: 60_000.0,
                host_power_monitor_idle_interval: 600_000.0,
                pause_when_host_locked: true,
                pause_when_host_low_power: true,
                pause_when_client_low_power: true,
                pause_when_on_battery: true,
            }
        );
    }

    #[test]
    fn base_profile_uses_the_profile_or_custom_base_with_default_fallback() {
        assert_eq!(
            get_background_activity_base_profile(&base_settings(
                BackgroundActivityProfileSelection::Performance
            )),
            BackgroundActivityProfile::Performance
        );
        let custom_with_base = BackgroundActivitySettings {
            base_profile: Some(BackgroundActivityProfile::BatterySaver),
            ..base_settings(BackgroundActivityProfileSelection::Custom)
        };
        assert_eq!(
            get_background_activity_base_profile(&custom_with_base),
            BackgroundActivityProfile::BatterySaver
        );
        let custom_without_base = base_settings(BackgroundActivityProfileSelection::Custom);
        assert_eq!(
            get_background_activity_base_profile(&custom_without_base),
            DEFAULT_BACKGROUND_ACTIVITY_PROFILE
        );
    }

    #[test]
    fn resolve_applies_custom_overrides_over_the_base_preset() {
        let preset = base_settings(BackgroundActivityProfileSelection::Performance);
        assert_eq!(
            resolve_background_activity_settings(&preset),
            get_background_activity_preset_settings(BackgroundActivityProfile::Performance)
        );
        let custom = BackgroundActivitySettings {
            base_profile: Some(BackgroundActivityProfile::Performance),
            overrides: BackgroundActivityOverrides {
                automatic_git_fetch_interval: Some(1_000.0),
                pause_when_on_battery: Some(true),
                ..empty_overrides()
            },
            ..base_settings(BackgroundActivityProfileSelection::Custom)
        };
        let resolved = resolve_background_activity_settings(&custom);
        assert_eq!(resolved.profile, BackgroundActivityProfile::Performance);
        assert_eq!(resolved.automatic_git_fetch_interval, 1_000.0);
        assert_eq!(resolved.provider_health_refresh_interval, 60_000.0);
        assert_eq!(resolved.pause_when_on_battery, true);
        assert_eq!(resolved.pause_when_client_low_power, false);
        assert!(durations_equal(
            resolved.automatic_git_fetch_interval,
            1_000.0
        ));
        assert!(!durations_equal(
            resolved.automatic_git_fetch_interval,
            1_001.0
        ));
        assert!(resolved_settings_equal(
            &resolved,
            &ResolvedBackgroundActivitySettings {
                profile: BackgroundActivityProfile::Balanced,
                ..resolved
            }
        ));
    }

    #[test]
    fn normalize_non_custom_returns_a_clean_preset_selection() {
        let dirty = BackgroundActivitySettings {
            schema_version: 1,
            profile: BackgroundActivityProfileSelection::BatterySaver,
            base_profile: Some(BackgroundActivityProfile::Performance),
            overrides: BackgroundActivityOverrides {
                pause_when_on_battery: Some(false),
                ..empty_overrides()
            },
        };
        assert_eq!(
            normalize_background_activity_settings(&dirty),
            base_settings(BackgroundActivityProfileSelection::BatterySaver)
        );
    }

    #[test]
    fn normalize_custom_collapses_equivalent_presets_in_priority_order() {
        let performance_match = BackgroundActivitySettings {
            base_profile: Some(BackgroundActivityProfile::Performance),
            ..base_settings(BackgroundActivityProfileSelection::Custom)
        };
        assert_eq!(
            normalize_background_activity_settings(&performance_match),
            base_settings(BackgroundActivityProfileSelection::Performance)
        );
        let balanced_match = BackgroundActivitySettings {
            base_profile: Some(BackgroundActivityProfile::Performance),
            overrides: BackgroundActivityOverrides {
                automatic_git_fetch_interval: Some(DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL),
                provider_health_refresh_interval: Some(DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL),
                host_power_monitor_idle_interval: Some(300_000.0),
                pause_when_host_low_power: Some(true),
                pause_when_client_low_power: Some(true),
                ..empty_overrides()
            },
            ..base_settings(BackgroundActivityProfileSelection::Custom)
        };
        assert_eq!(
            normalize_background_activity_settings(&balanced_match),
            base_settings(BackgroundActivityProfileSelection::Balanced)
        );
    }

    #[test]
    fn normalize_custom_keeps_only_fields_different_from_the_base_preset() {
        let custom = BackgroundActivitySettings {
            base_profile: Some(BackgroundActivityProfile::Balanced),
            overrides: BackgroundActivityOverrides {
                automatic_git_fetch_interval: Some(5_000.0),
                pause_when_on_battery: Some(true),
                ..empty_overrides()
            },
            ..base_settings(BackgroundActivityProfileSelection::Custom)
        };
        assert_eq!(
            normalize_background_activity_settings(&custom),
            BackgroundActivitySettings {
                schema_version: 1,
                profile: BackgroundActivityProfileSelection::Custom,
                base_profile: Some(BackgroundActivityProfile::Balanced),
                overrides: BackgroundActivityOverrides {
                    automatic_git_fetch_interval: Some(5_000.0),
                    pause_when_on_battery: Some(true),
                    ..empty_overrides()
                },
            }
        );
    }

    #[test]
    fn legacy_server_fields_only_apply_when_background_activity_is_default_and_they_differ() {
        let defaults = defaults_server_settings();
        assert_eq!(
            resolve_server_background_activity_settings(&defaults),
            get_background_activity_preset_settings(BackgroundActivityProfile::Balanced)
        );
        assert_eq!(
            normalize_server_background_activity_settings(&defaults),
            base_settings(BackgroundActivityProfileSelection::Balanced)
        );

        let legacy_matching = server_settings(
            base_settings(BackgroundActivityProfileSelection::Balanced),
            BackgroundActivityProfile::BatterySaver,
            0.0,
            900_000.0,
        );
        assert_eq!(
            resolve_server_background_activity_settings(&legacy_matching),
            get_background_activity_preset_settings(BackgroundActivityProfile::BatterySaver)
        );
        assert_eq!(
            normalize_server_background_activity_settings(&legacy_matching),
            base_settings(BackgroundActivityProfileSelection::BatterySaver)
        );

        let legacy_partial = server_settings(
            base_settings(BackgroundActivityProfileSelection::Balanced),
            BackgroundActivityProfile::Performance,
            15_000.0,
            120_000.0,
        );
        let resolved = resolve_server_background_activity_settings(&legacy_partial);
        assert_eq!(resolved.profile, BackgroundActivityProfile::Performance);
        assert_eq!(resolved.provider_health_refresh_interval, 120_000.0);
        assert_eq!(
            normalize_server_background_activity_settings(&legacy_partial),
            BackgroundActivitySettings {
                schema_version: 1,
                profile: BackgroundActivityProfileSelection::Custom,
                base_profile: Some(BackgroundActivityProfile::Performance),
                overrides: BackgroundActivityOverrides {
                    provider_health_refresh_interval: Some(120_000.0),
                    ..empty_overrides()
                },
            }
        );

        let non_default = ServerSettings {
            background_activity: base_settings(BackgroundActivityProfileSelection::BatterySaver),
            ..legacy_partial
        };
        assert_eq!(
            resolve_server_background_activity_settings(&non_default),
            get_background_activity_preset_settings(BackgroundActivityProfile::BatterySaver)
        );
    }
}
