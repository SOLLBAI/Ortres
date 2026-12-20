#![allow(dead_code)]
//! Port of `apps/server/src/textGeneration/TextGenerationPresets.ts`.

/// `TextGenerationPolicy` from `packages/provider-core/src/server/textGenerationPolicy.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextGenerationPolicy {
    pub kind: &'static str,
    pub commit_instructions: Option<&'static str>,
    pub change_request_instructions: Option<&'static str>,
    pub branch_instructions: Option<&'static str>,
    pub infer_repository_conventions: bool,
}

/// `conventionalCommitsTextGenerationPolicy`.
pub const CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY: TextGenerationPolicy =
    TextGenerationPolicy {
        kind: "conventional_commits",
        commit_instructions: Some(
            "Use Conventional Commits when generating commit subjects. Prefer the narrowest accurate type and include a scope only when it is obvious from the diff. Start the description after the colon with a lowercase word, never a proper noun or acronym, because commitlint rejects a capitalized description.",
        ),
        change_request_instructions: Some(
            "Keep the change request title concise. When the listed commits use Conventional Commits, write the title as a Conventional Commit subject too, for example 'feat(web): add a recorder', with the narrowest accurate type, a scope only when obvious, and a lowercase description. Otherwise do not force Conventional Commit syntax into the title.",
        ),
        branch_instructions: None,
        infer_repository_conventions: false,
    };

/// `repositoryConventionsTextGenerationPolicy`.
pub const REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY: TextGenerationPolicy =
    TextGenerationPolicy {
        kind: "repo_conventions",
        commit_instructions: Some(
            "Follow the repository's established commit message style when examples are available.",
        ),
        change_request_instructions: Some(
            "Follow the repository's established change request title and body style when examples are available.",
        ),
        branch_instructions: None,
        infer_repository_conventions: true,
    };

/// `customTextGenerationPolicy`; `overrides.kind` is ignored and replaced with `"custom"`.
pub fn custom_text_generation_policy(overrides: TextGenerationPolicy) -> TextGenerationPolicy {
    TextGenerationPolicy {
        kind: "custom",
        commit_instructions: overrides.commit_instructions,
        change_request_instructions: overrides.change_request_instructions,
        branch_instructions: overrides.branch_instructions,
        infer_repository_conventions: overrides.infer_repository_conventions,
    }
}

#[cfg(test)]
#[allow(
    clippy::assertions_on_constants,
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used
)]
mod tests {
    use super::*;

    #[test]
    fn conventional_commits_policy_keeps_kind_and_instructions() {
        assert_eq!(
            CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY.kind,
            "conventional_commits"
        );
        assert_eq!(
            CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY.commit_instructions,
            Some(
                "Use Conventional Commits when generating commit subjects. Prefer the narrowest accurate type and include a scope only when it is obvious from the diff. Start the description after the colon with a lowercase word, never a proper noun or acronym, because commitlint rejects a capitalized description."
            )
        );
        assert_eq!(
            CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY.change_request_instructions,
            Some(
                "Keep the change request title concise. When the listed commits use Conventional Commits, write the title as a Conventional Commit subject too, for example 'feat(web): add a recorder', with the narrowest accurate type, a scope only when obvious, and a lowercase description. Otherwise do not force Conventional Commit syntax into the title."
            )
        );
        assert_eq!(
            CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY.branch_instructions,
            None
        );
        assert!(!CONVENTIONAL_COMMITS_TEXT_GENERATION_POLICY.infer_repository_conventions);
    }

    #[test]
    fn repository_conventions_policy_infers_conventions() {
        assert_eq!(
            REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY.kind,
            "repo_conventions"
        );
        assert_eq!(
            REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY.commit_instructions,
            Some(
                "Follow the repository's established commit message style when examples are available."
            )
        );
        assert_eq!(
            REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY.change_request_instructions,
            Some(
                "Follow the repository's established change request title and body style when examples are available."
            )
        );
        assert_eq!(
            REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY.branch_instructions,
            None
        );
        assert!(REPOSITORY_CONVENTIONS_TEXT_GENERATION_POLICY.infer_repository_conventions);
    }

    #[test]
    fn custom_policy_sets_custom_kind_and_applies_overrides() {
        let defaults = custom_text_generation_policy(TextGenerationPolicy {
            kind: "ignored",
            commit_instructions: None,
            change_request_instructions: None,
            branch_instructions: None,
            infer_repository_conventions: false,
        });
        assert_eq!(defaults.kind, "custom");
        assert_eq!(defaults.commit_instructions, None);
        assert_eq!(defaults.change_request_instructions, None);
        assert_eq!(defaults.branch_instructions, None);
        assert!(!defaults.infer_repository_conventions);

        let overridden = custom_text_generation_policy(TextGenerationPolicy {
            kind: "ignored",
            commit_instructions: Some("custom commit instructions"),
            change_request_instructions: Some("custom change request instructions"),
            branch_instructions: Some("custom branch instructions"),
            infer_repository_conventions: true,
        });
        assert_eq!(overridden.kind, "custom");
        assert_eq!(
            overridden.commit_instructions,
            Some("custom commit instructions")
        );
        assert_eq!(
            overridden.change_request_instructions,
            Some("custom change request instructions")
        );
        assert_eq!(
            overridden.branch_instructions,
            Some("custom branch instructions")
        );
        assert!(overridden.infer_repository_conventions);
    }
}
