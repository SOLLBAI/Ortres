#![allow(dead_code)]

//! Deletion, launch checks and the provider context of an agent profile, ported from
//! `apps/server/src/agentProfiles/AgentProfileService.ts` lines 458–578.

use ortres_shared::js_text::js_trim;

use super::{
    AgentProfileError, AgentProfileErrorReason, AgentProfileNotLaunchableError,
    AgentProfileService, MAX_RETIRED_IDS_BYTES, NotLaunchableReason, PublishedSnapshot,
    StoredAgentProfile, check_turn, decode_retired_ids, read_guarded, remove_file_if_present,
};

impl AgentProfileService {
    /// The profile a new thread may start as, or a clear refusal. The outer error is a profile
    /// directory that could not be read or saved.
    pub async fn require_launchable(
        &self,
        id: &str,
    ) -> Result<Result<StoredAgentProfile, AgentProfileNotLaunchableError>, AgentProfileError> {
        let current = self.refresh().await?.snapshot;
        let refused = |reason: NotLaunchableReason, profile_name: Option<String>| {
            Ok(Err(AgentProfileNotLaunchableError {
                profile_id: id.to_string(),
                reason,
                profile_name,
            }))
        };
        match current.profile(id) {
            None if current.has_issue(id) => refused(NotLaunchableReason::Unusable, None),
            None => refused(NotLaunchableReason::Unknown, None),
            Some(stored) if stored.file.archived_at.is_some() => refused(
                NotLaunchableReason::Archived,
                Some(stored.file.fields.name.clone()),
            ),
            Some(stored) => Ok(Ok(stored.clone())),
        }
    }

    pub async fn delete(&self, id: &str) -> Result<(), AgentProfileError> {
        self.in_turn(Some(id), |held| async move {
            let PublishedSnapshot {
                snapshot,
                mut retired,
                ..
            } = self.refresh().await?;
            match snapshot.profile(id) {
                None if !snapshot.has_issue(id) => {
                    return Err(AgentProfileError::new(
                        AgentProfileErrorReason::NotFound,
                        Some(id),
                    ));
                }
                Some(stored) if stored.file.archived_at.is_none() => {
                    return Err(AgentProfileError::new(
                        AgentProfileErrorReason::NotArchived,
                        Some(id),
                    ));
                }
                _ => {}
            }
            // Retire the id first, so a failed removal never frees it for reuse. Preserve a
            // corrupt retired list on disk instead of wiping it: the bytes may be recoverable.
            if retired.insert(id.to_string()) {
                let corrupt = read_guarded(&self.retired_ids_path(), MAX_RETIRED_IDS_BYTES)
                    .is_some_and(|raw| {
                        !js_trim(&raw).is_empty() && decode_retired_ids(&raw).is_err()
                    });
                if !corrupt {
                    check_turn(&held, id)?;
                    self.write_retired_ids(&retired, Some(id))?;
                }
            }
            // Repeating a delete that only got as far as retiring the id is harmless.
            check_turn(&held, id)?;
            remove_file_if_present(&self.path_for(id))
                .map_err(|cause| AgentProfileError::unavailable(Some(id), cause))?;
            (self.refresh().await).map_err(AgentProfileError::after_write)?;
            Ok(())
        })
        .await
    }
}

pub const AGENT_PROFILE_CONTEXT_KEY: &str = "agent_profile";

/// What `agent_profile_model_context` adds to a provider turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProfileModelContext {
    pub key: &'static str,
    pub trusted: bool,
    pub text: String,
}

/// `agentProfileModelContext`: the profile's instructions as a provider turn sends them. Archived
/// profiles still apply.
pub fn agent_profile_model_context(
    service: &AgentProfileService,
    profile_id: Option<&str>,
) -> Option<AgentProfileModelContext> {
    let fields = service.find(profile_id?)?.file.fields;
    if js_trim(&fields.instructions).is_empty() {
        return None;
    }
    Some(AgentProfileModelContext {
        key: AGENT_PROFILE_CONTEXT_KEY,
        trusted: true,
        text: format!(
            "The user runs this thread as the agent \"{}\". Follow these instructions for the whole thread:\n\n{}",
            fields.name, fields.instructions
        ),
    })
}

/// `layerEmpty`: no profiles, for runtimes that do not read them. It has no directory, so it never
/// touches the disk and refuses writes.
pub fn layer_empty() -> AgentProfileService {
    AgentProfileService::unread(String::new(), None)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::StreamExt;
    use pretty_assertions::assert_eq;

    use super::super::{AgentProfileFields, AgentProfileSnapshot};
    use super::*;

    #[tokio::test]
    async fn the_empty_layer_has_no_profiles_and_accepts_none() {
        let profiles = layer_empty();
        assert_eq!(
            profiles.list().await.unwrap(),
            AgentProfileSnapshot::default()
        );
        assert_eq!(profiles.find("reviewer"), None);
        assert_eq!(
            profiles.require_launchable("reviewer").await.unwrap(),
            Err(AgentProfileNotLaunchableError {
                profile_id: "reviewer".to_string(),
                reason: NotLaunchableReason::Unknown,
                profile_name: None,
            })
        );
        assert_eq!(
            profiles.stream_changes().next().await,
            Some(AgentProfileSnapshot::default())
        );
        let input = AgentProfileFields {
            name: "Reviewer".to_string(),
            instructions: "Review.".to_string(),
            ..AgentProfileFields::default()
        };
        assert_eq!(
            profiles.create(input).await.unwrap_err().reason,
            AgentProfileErrorReason::Unavailable
        );
    }
}
