#![allow(dead_code)]

//! Port of `apps/server/src/provider/AntigravityProvider.ts` lines 458–590 (part 2): what a
//! session, a sign-in or a workspace lookup changes in the published state.

use ortres_provider::provider_core::server_snapshot::ServerProvider;
use serde_json::{Map, Value, json};

use super::{
    AntigravityProvider, AntigravityProviderState, RUNTIME_MODES_WITHOUT_AUTO,
    build_antigravity_models_from_session, keep_latest_workspaces, lock, native_commands, text,
};

fn workspaces(draft: &Map<String, Value>) -> &[Value] {
    draft
        .get("workspaceSnapshots")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn workspace<'a>(entries: &'a [Value], cwd: &str) -> Option<&'a Value> {
    entries.iter().find(|entry| text(entry, "cwd") == Some(cwd))
}

impl AntigravityProvider {
    /// Publishes what `update` changed, and nothing when it changed nothing.
    fn update_metadata(&self, update: impl FnOnce(&mut AntigravityProviderState)) {
        self.shared.metadata.send_if_modified(|state| {
            let before = state.clone();
            update(state);
            *state != before
        });
    }

    /// `onConfigOptionsUpdated`.
    pub fn on_config_options_updated(&self, config_options: &[Value]) {
        self.shared.observe_thinking_levels(Some(config_options));
        let models = build_antigravity_models_from_session(
            &json!({ "configOptions": config_options }),
            &lock(&self.shared.thinking_levels),
        );
        self.update_metadata(|state| {
            if state.auth_status() == Some("authenticated") {
                state
                    .draft
                    .insert("models".to_owned(), Value::Array(models));
            }
        });
    }

    /// `onAvailableCommands`.
    pub fn on_available_commands(&self, commands: &[Value], cwd: Option<&str>) {
        if !self.shared.options.enabled {
            return;
        }
        let slash_commands = Value::Array(native_commands(commands));
        let updated_at = (self.shared.options.now_iso)();
        let cwd = cwd.filter(|cwd| !cwd.is_empty());
        let discovered = cwd.and_then(|cwd| lock(&self.shared.discovered_skills).get(cwd).cloned());
        self.update_metadata(|state| {
            if state.auth_status() == Some("unauthenticated") {
                return;
            }
            if let Some(cwd) = cwd {
                let mut entries = workspaces(&state.draft).to_vec();
                let skills = workspace(&entries, cwd)
                    .and_then(|entry| entry.get("skills"))
                    .cloned()
                    .or(discovered)
                    .unwrap_or_else(|| json!([]));
                entries.retain(|entry| text(entry, "cwd") != Some(cwd));
                entries.push(json!({
                    "cwd": cwd,
                    "checkedAt": updated_at,
                    "slashCommands": slash_commands,
                    "skills": skills,
                }));
                state.draft.insert(
                    "workspaceSnapshots".to_owned(),
                    keep_latest_workspaces(entries),
                );
            }
            state
                .draft
                .insert("slashCommands".to_owned(), slash_commands);
        });
    }

    /// `clearAccountMetadata`.
    async fn clear_account_metadata(&self) {
        let shared = &self.shared;
        shared.reset_usage().await;
        if !shared.options.enabled {
            return;
        }
        let updated_at = (shared.options.now_iso)();
        let mut auth = Map::new();
        auth.insert("status".to_owned(), json!("unauthenticated"));
        // `usesCredentials`: a Google account's label belongs to the account that signed out.
        if let Some(label) =
            shared.options.auth.as_ref().filter(|auth| {
                auth.auth_type == "gemini-api-key" || auth.auth_type == "agent-platform"
            })
        {
            auth.insert("type".to_owned(), json!(label.auth_type));
            auth.insert("label".to_owned(), json!(label.label));
        }
        let mut previous_modes = None;
        shared.metadata.send_modify(|state| {
            state.auth_revision += 1;
            state.usage_limits = None;
            let draft = &mut state.draft;
            previous_modes = draft.get("supportedRuntimeModes").cloned();
            draft.insert("auth".to_owned(), Value::Object(auth));
            draft.insert("status".to_owned(), json!("warning"));
            draft.insert("message".to_owned(), json!(shared.sign_in_message));
            draft.insert("checkedAt".to_owned(), json!(updated_at));
            for key in ["models", "slashCommands", "skills", "workspaceSnapshots"] {
                draft.insert(key.to_owned(), json!([]));
            }
            draft.insert(
                "supportedRuntimeModes".to_owned(),
                json!(RUNTIME_MODES_WITHOUT_AUTO),
            );
            draft.insert("supportsTextGeneration".to_owned(), json!(false));
        });
        let modes = RUNTIME_MODES_WITHOUT_AUTO.map(str::to_owned).to_vec();
        shared.remember_runtime_modes(previous_modes, modes).await;
        lock(&shared.discovered_skills).clear();
        lock(&shared.thinking_levels).clear();
    }

    /// `snapshotForCwd`; `skills` are what a disk scan of `cwd` just found.
    pub fn snapshot_for_cwd(&self, cwd: &str, skills: Option<&[Value]>) -> ServerProvider {
        if let Some(skills) = skills {
            lock(&self.shared.discovered_skills).insert(cwd.to_owned(), json!(skills));
            self.update_metadata(|state| {
                let entries = state
                    .draft
                    .get_mut("workspaceSnapshots")
                    .and_then(Value::as_array_mut);
                for entry in entries.into_iter().flatten() {
                    if text(entry, "cwd") == Some(cwd)
                        && let Some(entry) = entry.as_object_mut()
                    {
                        entry.insert("skills".to_owned(), json!(skills));
                    }
                }
            });
        }
        let mut draft = self.shared.metadata.borrow().published();
        let found = workspace(workspaces(&draft), cwd).cloned();
        let resolved_skills = skills
            .map(|skills| json!(skills))
            .or_else(|| found.as_ref()?.get("skills").cloned())
            .or_else(|| lock(&self.shared.discovered_skills).get(cwd).cloned())
            .unwrap_or_else(|| json!([]));
        if let Some(commands) = found.as_ref().and_then(|entry| entry.get("slashCommands")) {
            draft.insert("slashCommands".to_owned(), commands.clone());
        }
        draft.insert("skills".to_owned(), resolved_skills);
        (self.shared.options.stamp_identity)(draft)
    }

    /// `onSignedIn`. The new sign-in may be another account. Clear and republish its limits so a
    /// failed read cannot fall back to them; the session start then reads the new account's
    /// limits.
    pub async fn on_signed_in(&self) {
        self.shared.reset_usage().await;
        self.update_metadata(|state| state.usage_limits = None);
        let refresh = self.shared.republish.borrow().clone();
        if let Some(refresh) = refresh {
            super::publishing_usage(refresh()).await;
        }
    }

    /// `onSignedOut`.
    pub async fn on_signed_out(&self) {
        self.clear_account_metadata().await;
    }

    /// `onAuthRequired`.
    pub async fn on_auth_required(&self) {
        self.clear_account_metadata().await;
    }
}
