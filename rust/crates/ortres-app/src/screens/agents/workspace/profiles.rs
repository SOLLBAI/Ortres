//! The agent profiles a lone agent's sessions run with (`agentProfileLink.ts`,
//! `useSyncAgentProfile.ts`, `AgentSessionPane.tsx`).

use std::collections::HashMap;

use gpui_kit::*;
use serde_json::{Value, json};

use super::access::{resolve_mode, runtime_mode};
use super::document::{self as document, by_id, list, some_text, text};
use super::{PageEvent, Workspace, command_id, new_id};
use crate::data::{PROVIDERS_MANAGE, StreamWatch};
use crate::live;
use crate::live::commands::holds;
use crate::screens::agents::strings::with;

const NAME_MAX: usize = 64;
const DESCRIPTION_MAX: usize = 280;
const INSTRUCTIONS_MAX: usize = 16_000;
/// The fields of an agent that its profile carries.
const FIELDS: [&str; 6] = [
    "name",
    "role",
    "description",
    "instructions",
    "model",
    "providerInstanceId",
];
/// What only Settings edits; an update without them would erase them.
const KEPT: [&str; 5] = [
    "modelSelection",
    "icon",
    "accentColor",
    "runtimeMode",
    "interactionMode",
];

const PROFILE_UPDATED: &str = "Agent profile updated";
const PROFILE_SAVED: &str = "Saved as agent profile {name}";
const USE_PROFILE: &str = "Start a thread with it from the composer's profile picker.";
const PROFILE_NOT_SAVED: &str = "Could not save the agent profile";

#[derive(Default)]
pub struct Profiles {
    watch: Option<StreamWatch>,
    asked: bool,
    /// The newest answer of the server to each change, which can be ahead of the stream.
    answers: HashMap<String, Value>,
    saving: bool,
    again: Option<String>,
}

fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// `workspaceAgentProfileFields`
pub fn profile_fields(agent: &Value) -> Value {
    let name = cut(text(agent, "name").trim(), NAME_MAX);
    let name = match name.trim() {
        "" => "Agent",
        name => name,
    };
    let mut fields = json!({
        "name": name,
        "instructions": cut(text(agent, "instructions"), INSTRUCTIONS_MAX),
    });
    let description = match text(agent, "description").trim() {
        "" => text(agent, "role").trim(),
        description => description,
    };
    if !description.is_empty() {
        fields["description"] = json!(cut(description, DESCRIPTION_MAX));
    }
    let (provider, model) = (
        text(agent, "providerInstanceId"),
        text(agent, "model").trim(),
    );
    if !provider.is_empty() && !model.is_empty() {
        fields["modelSelection"] = json!({ "instanceId": provider, "model": model });
    }
    fields
}

/// `linkedProfileUpdateFields`, with the revision the change starts from.
pub fn profile_update(agent: &Value, linked: &Value) -> Value {
    let mut fields = profile_fields(agent);
    for key in KEPT {
        if fields.get(key).is_none()
            && let Some(value) = linked.get(key)
        {
            fields[key] = value.clone();
        }
    }
    fields["id"] = linked["id"].clone();
    fields["expectedRevision"] = linked["revision"].clone();
    fields
}

/// `sessionTitleFromMessage`
pub fn session_title(message: &str) -> String {
    let line = message.trim().lines().next().unwrap_or_default().trim();
    if line.chars().count() > 80 {
        format!("{}…", cut(line, 79).trim_end())
    } else {
        line.to_owned()
    }
}

const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

impl Workspace {
    /// Starts to follow the profiles of the server, once.
    pub fn load_profiles(&mut self, cx: &mut Context<Self>) {
        if self.profiles.asked || self._live.is_none() || !self.connected {
            return;
        }
        self.profiles.asked = true;
        live::run(
            cx,
            |data| async move { data.watch_agent_profiles(None).await },
            |this: &mut Self, watch, cx| {
                match watch {
                    Ok(watch) => this.profiles.watch = Some(watch),
                    // Asking again at once would draw and ask without end while there is no answer.
                    Err(_) => cx
                        .spawn(async move |this, cx| {
                            cx.background_executor().timer(RETRY_AFTER).await;
                            this.update(cx, |this, cx| {
                                this.profiles.asked = false;
                                cx.notify();
                            })
                            .ok();
                        })
                        .detach(),
                }
                cx.notify();
            },
        );
    }

    /// `None` until the server has answered.
    fn profile_list(&self) -> Option<Vec<Value>> {
        let latest = self.profiles.watch.as_ref()?.latest()?;
        Some(
            list(&latest, "profiles")
                .iter()
                .map(|profile| {
                    self.profiles
                        .answers
                        .get(text(profile, "id"))
                        .filter(|answer| text(answer, "updatedAt") > text(profile, "updatedAt"))
                        .unwrap_or(profile)
                        .clone()
                })
                .collect(),
        )
    }

    pub fn profile(&self, id: &str) -> Option<Value> {
        by_id(&self.profile_list()?, id).cloned()
    }

    /// Saves an edit of a lone agent into its profile, so its sessions follow the agent.
    pub fn sync_profile(&mut self, agent_id: &str, patch: &Value, cx: &mut Context<Self>) {
        if FIELDS.iter().any(|field| patch.get(field).is_some()) {
            self.save_profile(agent_id, cx);
        }
    }

    /// Whether an agent can be saved as a profile now; `Some(true)` when it has one already.
    pub fn has_profile(&self, agent: &Value, cx: &App) -> Option<bool> {
        let profiles = self
            .profile_list()
            .filter(|_| holds(cx, PROVIDERS_MANAGE))?;
        let linked = some_text(agent, "profileId").and_then(|id| by_id(&profiles, id));
        Some(linked.is_some())
    }

    pub fn is_saving_profile(&self) -> bool {
        self.profiles.saving
    }

    /// Saves an agent as a profile of the server, or into the one it has
    /// (`WorkspaceAgentProfileButton.tsx`).
    pub fn save_as_profile(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        let Some(agent) = document::agent(&self.doc, agent_id).filter(|_| !self.profiles.saving)
        else {
            return;
        };
        let linked = some_text(agent, "profileId").and_then(|id| self.profile(id));
        let is_update = linked.is_some();
        let (method, payload) = match &linked {
            Some(linked) => ("agentProfiles.update", profile_update(agent, linked)),
            None => ("agentProfiles.create", profile_fields(agent)),
        };
        self.profiles.saving = true;
        cx.notify();
        let agent_id = agent_id.to_owned();
        live::call(cx, method, payload, move |this: &mut Self, answer, cx| {
            this.profiles.saving = false;
            match answer {
                Ok(answer) => {
                    let profile = &answer["profile"];
                    this.keep_answer(profile);
                    let title = if is_update {
                        PROFILE_UPDATED.to_owned()
                    } else {
                        with(PROFILE_SAVED, "name", text(profile, "name"))
                    };
                    this.update_agent(&agent_id, json!({ "profileId": profile["id"] }), cx);
                    cx.emit(PageEvent::Done(title, USE_PROFILE.to_owned()));
                }
                Err(error) => {
                    let title = PROFILE_NOT_SAVED.to_owned();
                    cx.emit(PageEvent::Failed(title, error.to_string()));
                }
            }
            if let Some(again) = this.profiles.again.take() {
                this.save_profile(&again, cx);
            }
            cx.notify();
        });
    }

    fn save_profile(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        if self.profiles.saving {
            self.profiles.again = Some(agent_id.to_owned());
            return;
        }
        let Some(agent) = document::agent(&self.doc, agent_id)
            .filter(|agent| some_text(agent, "groupId").is_none())
        else {
            return;
        };
        let Some(linked) = some_text(agent, "profileId").and_then(|id| self.profile(id)) else {
            return;
        };
        let name = text(agent, "name").to_owned();
        let update = profile_update(agent, &linked);
        self.profiles.saving = true;
        live::call(
            cx,
            "agentProfiles.update",
            update,
            move |this: &mut Self, answer, cx| {
                this.profiles.saving = false;
                match answer {
                    Ok(answer) => this.keep_answer(&answer["profile"]),
                    Err(error) => {
                        let title = format!("Could not update {name}'s sessions");
                        cx.emit(PageEvent::Failed(title, error.to_string()));
                    }
                }
                if let Some(again) = this.profiles.again.take() {
                    this.save_profile(&again, cx);
                }
            },
        );
    }

    fn keep_answer(&mut self, profile: &Value) {
        let id = text(profile, "id").to_owned();
        self.profiles.answers.insert(id, profile.clone());
    }

    /// Starts a session with a lone agent; `started` gets its thread. An agent without a profile,
    /// or whose profile was deleted, gets one now.
    pub fn start_session(
        &mut self,
        agent_id: &str,
        project_id: String,
        message: String,
        started: impl FnOnce(Result<String, String>, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = document::agent(&self.doc, agent_id).cloned() else {
            return;
        };
        let linked = some_text(&agent, "profileId")
            .filter(|id| {
                self.profile_list()
                    .is_none_or(|all| by_id(&all, id).is_some())
            })
            .map(str::to_owned);
        if let Some(profile) = linked {
            launch(&agent, &profile, &project_id, message, started, cx);
            return;
        }
        live::call(
            cx,
            "agentProfiles.create",
            profile_fields(&agent),
            move |this: &mut Self, answer, cx| match answer {
                Ok(answer) => {
                    this.keep_answer(&answer["profile"]);
                    let profile = text(&answer["profile"], "id").to_owned();
                    this.update_agent(text(&agent, "id"), json!({ "profileId": profile }), cx);
                    launch(&agent, &profile, &project_id, message, started, cx);
                }
                Err(error) => started(Err(error.to_string()), cx),
            },
        );
    }
}

/// `orchestration.launchThread`, as the web app calls it for a first message.
pub fn launch_payload(agent: &Value, profile: &str, project: &str, message: &str) -> Value {
    json!({
        "commandId": command_id(),
        "creationSource": "web",
        "threadId": new_id(),
        "projectId": project,
        "title": session_title(message),
        "generateTitle": true,
        "modelSelection": {
            "instanceId": text(agent, "providerInstanceId"),
            "model": text(agent, "model"),
        },
        "runtimeMode": runtime_mode(resolve_mode(agent, None)),
        "interactionMode": "default",
        "workspaceStrategy": { "type": "root" },
        "agentProfileId": profile,
        "initialMessage": { "messageId": new_id(), "text": message, "attachments": [] },
    })
}

fn launch(
    agent: &Value,
    profile: &str,
    project: &str,
    message: String,
    started: impl FnOnce(Result<String, String>, &mut App) + 'static,
    cx: &mut Context<Workspace>,
) {
    let payload = launch_payload(agent, profile, project, &message);
    let thread = text(&payload, "threadId").to_owned();
    live::call(
        cx,
        "orchestration.launchThread",
        payload,
        move |_, answer, cx| {
            started(
                answer.map(|_| thread).map_err(|error| error.to_string()),
                cx,
            );
        },
    );
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn an_update_keeps_what_only_the_profile_has() {
        let agent = json!({
            "name": " ", "role": "Writes docs", "description": "", "instructions": "Be brief.",
            "model": "", "providerInstanceId": "codex",
        });
        let linked = json!({
            "id": "p1", "revision": 3, "name": "Old", "icon": "pen", "runtimeMode": "full-access",
            "modelSelection": { "instanceId": "claude", "model": "opus" },
        });
        assert_eq!(
            profile_update(&agent, &linked),
            json!({
                "name": "Agent", "instructions": "Be brief.", "description": "Writes docs",
                "modelSelection": { "instanceId": "claude", "model": "opus" },
                "icon": "pen", "runtimeMode": "full-access", "id": "p1", "expectedRevision": 3,
            })
        );
    }

    #[test]
    fn a_session_is_named_after_its_first_line() {
        assert_eq!(session_title("  Fix it\nplease"), "Fix it");
        assert_eq!(session_title(&"a".repeat(90)).chars().count(), 80);
    }
}
