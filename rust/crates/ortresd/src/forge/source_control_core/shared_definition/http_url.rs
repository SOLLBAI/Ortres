#![allow(dead_code)]

//! Port of `packages/source-control-core/src/shared/definition.ts` lines 730–971 (X910).
//!
//! `http_url`, `in_order` and `canonical_key_path` are ported. The rest of the range
//! (`make_source_control_definition_registry` and its closures) is blocked on X909 (#2129) and
//! the lines 570–729 declarations: `project_change_request_host`, `default_repository_selector`,
//! `parse_git_remote_host`, `unknown_remote_provider`, `unknown_source_control_client`, and the
//! function fields on `SourceControlDefinition` that the registry calls. Those are not defined by
//! part 1 (`mod.rs`) or elsewhere in the Rust tree yet, so the registry is left out rather than
//! redefining them here.

use ortres_shared::git_remote::canonical_repository_path;

use super::SourceControlDefinition;

pub fn http_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    if url.scheme() == "https" || url.scheme() == "http" {
        Some(url)
    } else {
        None
    }
}

pub fn in_order(
    definitions: &[SourceControlDefinition],
    first_kinds: Option<&[String]>,
) -> Vec<SourceControlDefinition> {
    let mut first: Vec<SourceControlDefinition> = Vec::new();
    if let Some(first_kinds) = first_kinds {
        for kind in first_kinds {
            if let Some(definition) = definitions
                .iter()
                .find(|definition| &definition.kind == kind)
            {
                first.push(definition.clone());
            }
        }
    }
    let mut ordered = first.clone();
    for definition in definitions {
        if !first.iter().any(|entry| entry.kind == definition.kind) {
            ordered.push(definition.clone());
        }
    }
    ordered
}

pub fn canonical_key_path(key: &str) -> String {
    match key.find('/') {
        None => key.to_owned(),
        Some(slash) => format!(
            "{}/{}",
            &key[..slash],
            canonical_repository_path(&key[slash + 1..])
        ),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::forge::source_control_core::shared_definition::{
        ChangeRequestTerminology, SourceControlDefinition,
    };

    fn make_definition(kind: &str) -> SourceControlDefinition {
        SourceControlDefinition {
            kind: kind.to_owned(),
            label: kind.to_owned(),
            picker_label: kind.to_owned(),
            icon: None,
            search_keywords: None,
            credentials: None,
            change_request: ChangeRequestTerminology {
                short_label: "PR".to_owned(),
                short_label_with_article: "a PR".to_owned(),
                singular: "pull request".to_owned(),
                plural: "pull requests".to_owned(),
            },
            repository_path_hint: "owner/repo".to_owned(),
            public_host: None,
            publish_description: String::new(),
        }
    }

    #[test]
    fn http_url_accepts_only_http_and_https() {
        assert_eq!(
            http_url("https://github.com/owner/repo/pull/12")
                .map(|url| url.to_string())
                .as_deref(),
            Some("https://github.com/owner/repo/pull/12")
        );
        assert!(http_url("http://example.com/a").is_some());
        assert!(http_url("ssh://github.com/owner/repo").is_none());
        assert!(http_url("not a url").is_none());
    }

    #[test]
    fn in_order_puts_requested_kinds_first_and_keeps_the_rest() {
        let definitions = vec![
            make_definition("github"),
            make_definition("gitlab"),
            make_definition("forgejo"),
        ];
        let ordered = in_order(
            &definitions,
            Some(&["forgejo".to_owned(), "github".to_owned()]),
        );
        let kinds: Vec<&str> = ordered.iter().map(|entry| entry.kind.as_str()).collect();
        assert_eq!(kinds, vec!["forgejo", "github", "gitlab"]);
        let unchanged_order = in_order(&definitions, None);
        let unchanged: Vec<&str> = unchanged_order
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect();
        assert_eq!(unchanged, vec!["github", "gitlab", "forgejo"]);
    }

    #[test]
    fn canonical_key_path_canonicalizes_the_repository_side_only() {
        assert_eq!(
            canonical_key_path("github.com/Owner/Repo.git"),
            "github.com/owner/repo.git"
        );
        assert_eq!(canonical_key_path("no-slash"), "no-slash");
        assert_eq!(
            canonical_key_path("host.example/Group/Sub/Repo"),
            "host.example/group/sub/repo"
        );
    }
}
