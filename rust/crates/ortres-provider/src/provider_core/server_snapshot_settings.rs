#![allow(dead_code)]
#![allow(clippy::type_complexity)]
//! Port of `packages/provider-core/src/server/snapshotSettings.ts`.

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;

/// `ProviderSnapshotSettings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSnapshotSettings<Settings> {
    pub provider: Settings,
    pub enable_provider_update_checks: bool,
}

fn make_provider_snapshot_settings<Settings: Clone>(
    provider: &Settings,
    settings: &Value,
) -> ProviderSnapshotSettings<Settings> {
    let enable_provider_update_checks = settings
        .get("enableProviderUpdateChecks")
        .and_then(Value::as_bool)
        // ServerSettings decodes this boolean with a default of true.
        .unwrap_or(true);
    ProviderSnapshotSettings {
        provider: provider.clone(),
        enable_provider_update_checks,
    }
}

/// `haveProviderSnapshotSettingsChanged`.
pub fn have_provider_snapshot_settings_changed<Settings: PartialEq>(
    previous: &ProviderSnapshotSettings<Settings>,
    next: &ProviderSnapshotSettings<Settings>,
) -> bool {
    previous != next
}

/// `makeProviderSnapshotSettingsSource`: the ProviderHost settings service is
/// passed explicitly as its getter and change stream.
pub fn make_provider_snapshot_settings_source<Settings>(
    provider: Settings,
    settings_get: &(dyn Fn() -> Result<Value, String> + Send + Sync),
    settings_changes: BoxStream<'static, Value>,
) -> (
    Result<ProviderSnapshotSettings<Settings>, String>,
    BoxStream<'static, ProviderSnapshotSettings<Settings>>,
)
where
    Settings: Clone + PartialEq + Send + Sync + 'static,
{
    let get_settings =
        settings_get().map(|settings| make_provider_snapshot_settings(&provider, &settings));
    let stream_provider = provider;
    let stream_settings = settings_changes
        .map(move |settings| make_provider_snapshot_settings(&stream_provider, &settings))
        .boxed();
    (get_settings, stream_settings)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    use futures::executor::block_on;
    use serde_json::json;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ProviderSettings {
        id: String,
    }

    fn provider(id: &str) -> ProviderSettings {
        ProviderSettings { id: id.to_owned() }
    }

    #[test]
    fn reads_enable_provider_update_checks_with_true_default() {
        let value = make_provider_snapshot_settings(&provider("claude"), &json!({}));
        assert_eq!(value.provider, provider("claude"));
        assert!(value.enable_provider_update_checks);

        let disabled = make_provider_snapshot_settings(
            &provider("claude"),
            &json!({ "enableProviderUpdateChecks": false }),
        );
        assert!(!disabled.enable_provider_update_checks);

        let enabled = make_provider_snapshot_settings(
            &provider("claude"),
            &json!({ "enableProviderUpdateChecks": true }),
        );
        assert!(enabled.enable_provider_update_checks);
    }

    #[test]
    fn compares_provider_and_update_check_flag() {
        let previous = ProviderSnapshotSettings {
            provider: provider("claude"),
            enable_provider_update_checks: true,
        };
        let same = previous.clone();
        assert!(!have_provider_snapshot_settings_changed(&previous, &same));

        let other_provider = ProviderSnapshotSettings {
            provider: provider("codex"),
            enable_provider_update_checks: true,
        };
        assert!(have_provider_snapshot_settings_changed(
            &previous,
            &other_provider
        ));

        let other_flag = ProviderSnapshotSettings {
            provider: provider("claude"),
            enable_provider_update_checks: false,
        };
        assert!(have_provider_snapshot_settings_changed(
            &previous,
            &other_flag
        ));
    }

    #[test]
    fn maps_initial_settings_and_settings_changes() {
        let getter = || Ok(json!({ "enableProviderUpdateChecks": true }));
        let changes = futures::stream::iter(vec![
            json!({ "enableProviderUpdateChecks": true }),
            json!({ "enableProviderUpdateChecks": false }),
            json!({}),
        ])
        .boxed();
        let (initial, stream) =
            make_provider_snapshot_settings_source(provider("claude"), &getter, changes);
        assert_eq!(
            initial.unwrap(),
            ProviderSnapshotSettings {
                provider: provider("claude"),
                enable_provider_update_checks: true,
            }
        );
        let updates: Vec<ProviderSnapshotSettings<ProviderSettings>> = block_on(stream.collect());
        assert_eq!(updates.len(), 3);
        assert!(updates[0].enable_provider_update_checks);
        assert!(!updates[1].enable_provider_update_checks);
        assert!(updates[2].enable_provider_update_checks);
        assert!(
            updates
                .iter()
                .all(|value| value.provider == provider("claude"))
        );
    }

    #[test]
    fn propagates_get_settings_error() {
        let getter = || Err("settings read failed".to_owned());
        let (initial, _stream) = make_provider_snapshot_settings_source(
            provider("claude"),
            &getter,
            futures::stream::empty().boxed(),
        );
        assert_eq!(initial.unwrap_err(), "settings read failed");
    }
}
