//! Cursor and Muse Code run in JavaScript SDKs, which this server cannot run. An instance that is
//! switched off needs no SDK and is listed as with Node; one that is on says what it lacks.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::ready;
use ortres_provider::provider_core::server_driver::{ProviderDriverCreateInput, ProviderInstance};
use ortres_provider::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotInput, DriverSnapshotServices,
    make_driver_snapshot, manual_only_maintenance, snapshot_json, unsupported_text_generation,
};
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_cursor::server_adapter::CURSOR_DRIVER_KIND;
use ortres_provider::provider_cursor::server_status::build_initial_cursor_provider_snapshot;
use ortres_provider::provider_cursor::settings::CursorSettings;
use ortres_provider::provider_muse::server_adapter::MUSE_PROVIDER;
use ortres_provider::provider_muse::server_status::make_pending_muse_provider;
use ortres_provider::provider_muse::settings::MuseSettings;
use serde_json::{Map, Value, json};

use super::thread_answers::{NO_CURSOR, NO_MUSE};
use crate::orchestrator_runtime::node_instances::NotHere;
use crate::provider::built_in_drivers::driver_with;
use crate::provider::provider_instance_registry::AnyProviderDriver;

pub fn switched_off_drivers(services: &DriverSnapshotServices) -> Vec<Arc<dyn AnyProviderDriver>> {
    vec![
        driver_with(CURSOR_DRIVER_KIND, services, |input, services| {
            create(CURSOR_DRIVER_KIND, NO_CURSOR, cursor_off, input, services)
        }),
        driver_with(MUSE_PROVIDER, services, |input, services| {
            create(MUSE_PROVIDER, NO_MUSE, muse_off, input, services)
        }),
    ]
}

fn cursor_off(settings: &CursorSettings, checked_at: &str) -> Map<String, Value> {
    let settings = CursorSettings {
        enabled: false,
        ..settings.clone()
    };
    let mut draft = build_initial_cursor_provider_snapshot(&settings, checked_at);
    // Node offers its sign-in here, which is a part of the SDK.
    let setup = json!({ "canAuthenticate": false, "canInstall": false });
    draft.insert("setup".to_owned(), setup);
    draft
}

fn muse_off(settings: &MuseSettings, checked_at: &str) -> Map<String, Value> {
    let settings = MuseSettings {
        enabled: false,
        ..settings.clone()
    };
    make_pending_muse_provider(&settings, checked_at)
}

async fn create<Config>(
    kind: &'static str,
    lacks: &'static str,
    draft: fn(&Config, &str) -> Map<String, Value>,
    input: ProviderDriverCreateInput<Config>,
    services: DriverSnapshotServices,
) -> Result<(ProviderInstance, DriverSnapshot<Config>), ProviderDriverError>
where
    Config: Clone + PartialEq + Send + Sync + 'static,
{
    let failure = |detail: &str, cause: Option<String>| ProviderDriverError {
        driver: kind.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: detail.to_owned(),
        cause,
    };
    if input.enabled {
        return Err(failure(lacks, None));
    }
    let identity = DriverIdentity::new(kind, &input);
    let continuation_identity = identity.continuation.clone();
    let (settings, now_iso) = (input.config.clone(), Arc::clone(&services.now_iso));
    let snapshot = make_driver_snapshot(
        DriverSnapshotInput {
            settings: input.config.clone(),
            identity,
            resolve_maintenance: manual_only_maintenance(kind),
            initial: draft(&input.config, &(services.now_iso)()),
            check: Arc::new(move || ready(draft(&settings, &now_iso())).boxed()),
            enrich_version_advisory: false,
        },
        &services,
    )
    .await
    .map_err(|cause| failure("Failed to build the provider snapshot.", Some(cause)))?;
    let instance = ProviderInstance {
        snapshot: snapshot_json(&snapshot).await,
        orchestration_adapter: Arc::new(NotHere {
            instance_id: input.instance_id.clone(),
            driver: kind.to_owned(),
            detail: lacks.to_owned(),
        }),
        instance_id: input.instance_id,
        driver_kind: kind.to_owned(),
        continuation_identity,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: false,
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        text_generation: Arc::new(unsupported_text_generation(lacks)),
        auth: None,
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}
