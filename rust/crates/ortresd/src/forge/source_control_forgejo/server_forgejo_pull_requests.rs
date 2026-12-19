#![allow(dead_code)]

//! Ported from `packages/source-control-forgejo/src/server/forgejoPullRequests.ts`.

use std::sync::LazyLock;

use ortres_shared::js_text::js_trim;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

const DRAFT_TITLE_PATTERN: &str = r"/^(?:\[WIP\]|WIP:)/i";

static DRAFT_TITLE_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| js_regex(DRAFT_TITLE_PATTERN));

pub type SourceControlProviderKind = String;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRequest {
    pub provider: SourceControlProviderKind,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_cross_repository: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_name_with_owner: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_repository_owner_login: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Repository {
    pub full_name: String,
    pub owner: RepositoryOwner,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RepositoryOwner {
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Branch {
    #[serde(rename = "ref")]
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub sha: String,
    pub repo: Option<Repository>,
}

fn js_regex(literal: &str) -> Option<Regex> {
    let body_and_flags = literal.strip_prefix('/')?;
    let slash = body_and_flags.rfind('/')?;
    let (body, flags_with_slash) = body_and_flags.split_at(slash);
    let flags = &flags_with_slash[1..];
    RegexBuilder::new(body)
        .case_insensitive(flags.contains('i'))
        .build()
        .ok()
}

pub fn forgejo_head_branch(pr: &ForgejoPullRequestSchema) -> String {
    let head = &pr.head;
    let label = head.label.as_deref();
    if head.r#ref.starts_with("refs/pull/")
        && label.is_some_and(|label| !label.is_empty())
        && head.repo.is_some()
        && pr.flow != Some(1)
    {
        label.unwrap_or(&head.r#ref).to_owned()
    } else {
        head.r#ref.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ForgejoPullRequestSchema {
    pub number: i64,
    pub title: String,
    pub html_url: String,
    pub state: String,
    pub merged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<i64>,
    pub base: Branch,
    pub head: Branch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Option<String>>,
}

pub fn to_forgejo_change_request(raw: &ForgejoPullRequestSchema) -> ChangeRequest {
    let head_repo = raw.head.repo.as_ref();
    let base_repo = raw.base.repo.as_ref();
    let is_cross_repository = matches!(
        (head_repo, base_repo),
        (Some(head), Some(base)) if head.full_name != base.full_name
    );
    let head_sha = {
        let trimmed = js_trim(&raw.head.sha);
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    };
    let is_draft = raw.draft.unwrap_or_else(|| {
        DRAFT_TITLE_REGEX
            .as_ref()
            .is_some_and(|regex| regex.is_match(&raw.title))
    });
    let state = if raw.merged {
        "merged"
    } else if raw.state == "closed" {
        "closed"
    } else {
        "open"
    };
    ChangeRequest {
        provider: "forgejo".to_owned(),
        number: raw.number,
        title: raw.title.clone(),
        url: raw.html_url.clone(),
        state: state.to_owned(),
        is_draft: Some(is_draft),
        base_ref_name: raw.base.r#ref.clone(),
        head_ref_name: forgejo_head_branch(raw),
        head_sha,
        closed_at: Some(raw.closed_at.clone().flatten()),
        merged_at: Some(raw.merged_at.clone().flatten()),
        updated_at: raw.updated_at.clone().flatten(),
        is_cross_repository: Some(is_cross_repository),
        head_repository_name_with_owner: Some(head_repo.map(|repo| repo.full_name.clone())),
        head_repository_owner_login: Some(head_repo.map(|repo| repo.owner.login.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn names_a_mounted_servers_heads_by_owner_and_repository_apart_from_forks()
    -> Result<(), Box<dyn std::error::Error>> {
        for owner in ["maria", "reviewer"] {
            let raw: ForgejoPullRequestSchema = serde_json::from_value(json!({
                "number": 42,
                "title": "Greeting",
                "html_url": "https://forgejo.example/forgejo/maria/project/pulls/42",
                "state": "open",
                "merged": false,
                "base": {
                    "ref": "main",
                    "sha": "base",
                    "repo": { "full_name": "maria/project", "owner": { "login": "maria" } },
                },
                "head": {
                    "ref": "greeting",
                    "sha": "head",
                    "repo": { "full_name": format!("{owner}/project"), "owner": { "login": owner } },
                },
            }))?;
            let change_request = to_forgejo_change_request(&raw);
            assert_eq!(change_request.head_ref_name, "greeting");
            assert_eq!(change_request.is_cross_repository, Some(owner != "maria"));
            assert_eq!(
                change_request.head_repository_name_with_owner,
                Some(Some(format!("{owner}/project")))
            );
            assert_eq!(
                change_request.head_repository_owner_login,
                Some(Some(owner.to_owned()))
            );
        }
        Ok(())
    }
}
