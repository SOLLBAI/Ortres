//! What Node's server answers about itself: the themes it publishes (OrtresdThemes.ts), and a clear
//! refusal of what only a Node server can do.

use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::CauseReason;
use serde_json::{Value, json};

use super::settings::SettingsService;
use super::text;
use crate::environment_theme::{
    ApplyInput, EnvironmentThemeError, EnvironmentThemeService, ThemeSettings, ThemeSettingsPatch,
    decode_theme, is_environment_theme_id,
};
use crate::node_calls::AnswerHere;
use crate::server_settings_codec::patch::decode_server_patch;
use crate::server_update_settings::Update;

impl ThemeSettings for SettingsService {
    fn update_settings(&self, patch: ThemeSettingsPatch) -> Result<(), String> {
        let mut changed = json!({
            "defaultTheme": patch.default_theme,
            "defaultThemeSetAt": patch.default_theme_set_at,
            "defaultAppearance": patch.default_appearance,
            "defaultAppearanceSetAt": patch.default_appearance_set_at,
        });
        if let Some(changed) = changed.as_object_mut() {
            changed.retain(|_, value| !value.is_null());
        }
        let update = Update {
            patch: decode_server_patch(&changed).ok_or("the choice does not fit the settings")?,
            instance_mutation: None,
        };
        // Not why: it can hold what the settings hold.
        let updated = self.update_now(&update);
        updated
            .map(drop)
            .map_err(|_| "the settings were not saved".to_owned())
    }

    fn default_theme(&self) -> Result<String, String> {
        let settings = self
            .now()
            .map_err(|_| "the settings were not read".to_owned())?;
        Ok(settings["defaultTheme"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }
}

/// A choice with a theme that does not fit counts as one of its appearance, if that fits.
fn decode_choice(payload: &Value) -> Option<ApplyInput> {
    let fields = payload.as_object()?;
    let appearance = match fields.get("appearance") {
        None => None,
        Some(Value::String(name)) if matches!(name.as_str(), "light" | "dark" | "system") => {
            Some(name.clone())
        }
        Some(_) => return None,
    };
    let theme_id = fields.get("themeId").and_then(Value::as_str);
    let theme = match fields.get("theme") {
        None => Some(None),
        Some(theme) => decode_theme(theme).map(Some),
    };
    match (
        theme_id.filter(|theme_id| is_environment_theme_id(theme_id)),
        theme,
    ) {
        (Some(theme_id), Some(theme)) => Some(ApplyInput {
            theme_id: Some(theme_id.to_owned()),
            theme,
            appearance,
        }),
        _ => appearance.map(|appearance| ApplyInput {
            theme_id: None,
            theme: None,
            appearance: Some(appearance),
        }),
    }
}

async fn apply(themes: &EnvironmentThemeService, payload: &Value) -> Value {
    let Some(choice) = decode_choice(payload) else {
        return json!({ "outcome": "unreadable" });
    };
    match themes.apply(choice).await {
        Ok(()) => json!({ "outcome": "applied" }),
        Err(EnvironmentThemeError::NotSelected { .. }) => json!({ "outcome": "notSelected" }),
        Err(refused) => json!({ "outcome": "refused", "message": refused.message() }),
    }
}

fn refusal(tag: &str) -> Option<&'static str> {
    match tag {
        "databaseStorageRestart" => Some("This server cannot restart itself"),
        "selfUpdateFacts"
        | "selfUpdateRequestLauncher"
        | "selfUpdateDesktopControl"
        | "selfUpdateInstallHold"
        | "selfUpdateInstallHoldRenew"
        | "selfUpdateInstallHoldRelease" => Some("This server cannot update itself without Node"),
        // Asked only while no threads run here; their owner cleans their records itself.
        "storageCleanupThreadRecords" => {
            Some("No threads run on this server, so their records stay as they are")
        }
        _ => None,
    }
}

/// Makes the folder of the themes under `state_dir`.
pub fn answer_here(state_dir: &Path, settings: SettingsService) -> anyhow::Result<AnswerHere> {
    let folder = text(&state_dir.join("themes"))?.to_owned();
    let themes = Arc::new(EnvironmentThemeService::make(folder, Arc::new(settings)));
    Ok(Box::new(move |tag, payload| {
        if let Some(refusal) = refusal(tag) {
            let refused = vec![CauseReason::Die(json!(refusal))];
            return Some(std::future::ready(Err(refused)).boxed());
        }
        if tag != "environmentThemeApply" {
            return None;
        }
        let (themes, payload) = (Arc::clone(&themes), payload.clone());
        // A task, so that a caller that gives up does not leave a theme published but not chosen.
        let applying = tokio::spawn(async move { apply(&themes, &payload).await });
        let applied = applying.map(|applied| {
            applied.map_err(|_| vec![CauseReason::Die(json!("The theme was not applied"))])
        });
        Some(applied.boxed())
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use super::super::new_database;
    use super::*;
    use crate::node_calls::{NodeCallError, NodeCalls};

    const GOLDEN: &str = include_str!("../../../../fixtures/golden/server_answers/node.json");
    const WAIT: Duration = Duration::from_secs(30);

    fn asked(home: &Path) -> (NodeCalls, SettingsService) {
        let database = home.join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let settings = SettingsService::open(home, database).unwrap();
        let node = NodeCalls::default();
        node.answer_here(answer_here(home, settings.clone()).unwrap());
        (node, settings)
    }

    #[tokio::test]
    async fn applies_and_refuses_themes_as_node_does() {
        let home = tempfile::tempdir().unwrap();
        let (node, settings) = asked(home.path());
        let golden: Value = serde_json::from_str(GOLDEN).unwrap();
        for step in golden["themes"].as_array().unwrap() {
            let choice = step["choice"].clone();
            let answer = node.call("environmentThemeApply", choice, WAIT).await;
            let files: BTreeMap<String, String> = std::fs::read_dir(home.path().join("themes"))
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let name = entry.file_name().into_string().unwrap();
                    (name, std::fs::read_to_string(entry.path()).unwrap())
                })
                .collect();
            let now = settings.get().await.unwrap();
            let left = json!({
                "choice": step["choice"],
                "answer": answer.unwrap(),
                "files": files,
                "settings": {
                    "defaultTheme": now["defaultTheme"],
                    "themeIsSet": now["defaultThemeSetAt"] != "",
                    "defaultAppearance": now["defaultAppearance"],
                    "appearanceIsSet": now["defaultAppearanceSetAt"] != "",
                },
            });
            assert_eq!(&left, step);
        }
        assert_eq!(settings.default_theme().unwrap(), "mine");
    }

    #[tokio::test]
    async fn says_what_it_cannot_do_and_leaves_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let (node, _settings) = asked(home.path());
        for (tag, said) in [
            (
                "databaseStorageRestart",
                "This server cannot restart itself",
            ),
            (
                "selfUpdateFacts",
                "This server cannot update itself without Node",
            ),
            (
                "storageCleanupThreadRecords",
                "No threads run on this server, so their records stay as they are",
            ),
        ] {
            assert_eq!(
                node.call(tag, Value::Null, WAIT).await,
                Err(NodeCallError::Failed(vec![CauseReason::Die(json!(said))]))
            );
        }
        assert_eq!(
            node.call("anotherTag", Value::Null, WAIT).await,
            Err(NodeCallError::NotConnected)
        );
    }
}
