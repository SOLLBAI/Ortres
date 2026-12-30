//! Port of `apps/server/src/provider/ProjectSettingsOverrideSweep.ts`.

use std::sync::Arc;

use anyhow::Context as _;
use ortres_store::project_store;
use serde_json::{Map, Value, json};

use crate::owned_tables::OwnedTables;
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;
use crate::watch_directory_replacements::AbortOnDrop;
use crate::without_node::settings::SettingsService;

/// `deletedProjectOverridePatch`.
pub fn deleted_project_override_patch(entry: Option<&Value>) -> Option<Value> {
    let worktree_cleanup = entry?.as_object()?.get("worktreeCleanup")?;
    // Keep cleanup policy for deleted threads; omitting providerInstances would preserve obsolete references in the merge.
    let mut patch = Map::new();
    patch.insert("worktreeCleanup".to_owned(), worktree_cleanup.clone());
    patch.insert("providerInstances".to_owned(), Value::Object(Map::new()));
    Some(Value::Object(patch))
}

/// At the start of the server, beside everything else.
pub fn start_sweep(settings: &SettingsService, tables: &Arc<OwnedTables>) -> AbortOnDrop {
    let (settings, tables) = (settings.clone(), Arc::clone(tables));
    AbortOnDrop(tokio::spawn(async move {
        if let Err(cause) = sweep(&settings, &tables).await {
            tracing::warn!(%cause, "Failed to sweep orphaned project settings overrides.");
        }
    }))
}

/// `sweep`.
async fn sweep(settings: &SettingsService, tables: &OwnedTables) -> anyhow::Result<()> {
    let current = settings.get().await?;
    let reader = tables.reader().await.context("the database did not open")?;
    let projects = reader
        .read(|connection| project_store::list_projects(connection, None, true))
        .await
        .context("the projects could not be read")?;
    let entries = current["projectSettingsOverrides"].as_object();
    let mut overrides = Map::new();
    for (project_id, entry) in entries.into_iter().flatten() {
        let project = projects
            .iter()
            .find(|project| &project.project_id == project_id);
        if project.is_some_and(|project| project.deleted_at.is_none()) {
            continue;
        }
        let patch = project.and_then(|_| deleted_project_override_patch(Some(entry)));
        if patch.as_ref() != Some(entry) {
            // `null` removes the entry.
            overrides.insert(project_id.clone(), json!(patch));
        }
    }
    if overrides.is_empty() {
        return Ok(());
    }
    let patch = json!({ "projectSettingsOverrides": overrides });
    let patch = decode_server_patch(&patch).context("the patch does not fit the settings")?;
    let update = Update {
        patch,
        instance_mutation: None,
    };
    settings.update(update).await?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::without_node::new_database;
    use ortres_store::migrations::LATEST_MIGRATION_ID;

    #[test]
    fn returns_none_for_an_undefined_or_cleanup_less_entry() {
        assert_eq!(deleted_project_override_patch(None), None);
        let without_cleanup = json!({
            "providerInstances": {"codex": {"enabled": false}},
        });
        assert_eq!(deleted_project_override_patch(Some(&without_cleanup)), None);
    }

    #[test]
    fn keeps_worktree_cleanup_and_clears_provider_instances() {
        let with_cleanup = json!({
            "worktreeCleanup": {"mode": "custom", "rules": {"worktreeAfterDays": 8}},
            "providerInstances": {"codex": {"enabled": false}},
            "defaultRuntimeMode": "full-access",
        });
        assert_eq!(
            deleted_project_override_patch(Some(&with_cleanup)),
            Some(json!({
                "worktreeCleanup": {"mode": "custom", "rules": {"worktreeAfterDays": 8}},
                "providerInstances": {},
            }))
        );
    }

    #[tokio::test]
    async fn drops_the_overrides_of_projects_that_are_gone() {
        let home = tempfile::tempdir().unwrap();
        let pull = json!({ "defaultAutoPull": true });
        let cleanup = json!({ "mode": "off" });
        let file = json!({
            "projectSettingsFolded": true,
            "projectSettingsOverrides": {
                "live": pull,
                "deleted": pull,
                "unknown": pull,
                "cleaning": { "worktreeCleanup": cleanup, "defaultAutoPull": true },
            },
        });
        std::fs::write(home.path().join("settings.json"), file.to_string()).unwrap();
        let database = home.path().join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch(
                "INSERT INTO projection_projects
                     (project_id, title, workspace_root, scripts_json, created_at, updated_at,
                      deleted_at)
                 VALUES
                     ('live', 'a', '/a', '[]', '2026-01-01T00:00:00.000Z',
                      '2026-01-01T00:00:00.000Z', NULL),
                     ('deleted', 'b', '/b', '[]', '2026-01-01T00:00:00.000Z',
                      '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z'),
                     ('cleaning', 'c', '/c', '[]', '2026-01-01T00:00:00.000Z',
                      '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z');",
            )
            .unwrap();
        let tables = Arc::new(OwnedTables::default());
        tables.set_location(database.clone(), LATEST_MIGRATION_ID);
        let settings = SettingsService::open(home.path(), database).unwrap();

        let mut sweeping = start_sweep(&settings, &tables);
        (&mut sweeping.0).await.unwrap();

        let now = settings.get().await.unwrap();
        let kept = now["projectSettingsOverrides"].as_object().unwrap();
        let mut ids: Vec<_> = kept.keys().map(String::as_str).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["cleaning", "live"]);
        assert_eq!(kept["live"], pull);
        assert_eq!(kept["cleaning"].get("defaultAutoPull"), None);
        assert_eq!(kept["cleaning"]["worktreeCleanup"], cleanup);
    }

    #[test]
    fn a_null_cleanup_is_still_defined_and_is_kept() {
        let with_null = json!({"worktreeCleanup": null});
        assert_eq!(
            deleted_project_override_patch(Some(&with_null)),
            Some(json!({"worktreeCleanup": null, "providerInstances": {}}))
        );
    }
}
