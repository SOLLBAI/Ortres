//! `sourceControlProvider.graphql.ts`: its documents, as the generator prints them, and the type
//! both read.
#![allow(dead_code)]

use serde::Deserialize;

use crate::forge::source_control_github::server_git_hub_issue_tracker::issues_graphql::Document;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadRepository {
    pub name: String,
    pub name_with_owner: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RepositoryOwner {
    #[serde(rename = "__typename")]
    pub typename: String,
    pub login: String,
}

/// Every field has to be there; one that may be null still has to be named.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestNode {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub base_ref_name: String,
    pub head_ref_name: String,
    pub head_ref_oid: String,
    pub state: String,
    pub is_draft: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub merged_at: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub closed_at: Option<String>,
    pub updated_at: String,
    pub is_cross_repository: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head_repository: Option<HeadRepository>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head_repository_owner: Option<RepositoryOwner>,
}

pub const PULL_REQUESTS_BY_HEAD: Document = Document {
    name: "PullRequestsByHead",
    query: r#"query PullRequestsByHead($owner:String!$name:String!$head:String!$states:[PullRequestState!]$first:Int!){repository(owner:$owner name:$name){pullRequests(headRefName:$head states:$states first:$first orderBy:{field:CREATED_AT direction:DESC}){nodes{...PullRequestNode}}}}fragment PullRequestNode on PullRequest{number title url baseRefName headRefName headRefOid state isDraft mergedAt closedAt updatedAt isCrossRepository headRepository{name nameWithOwner}headRepositoryOwner{__typename login}}"#,
};

pub const PULL_REQUEST_BY_NUMBER: Document = Document {
    name: "PullRequestByNumber",
    query: r#"query PullRequestByNumber($owner:String!$name:String!$number:Int!){repository(owner:$owner name:$name){pullRequest(number:$number){...PullRequestNode}}}fragment PullRequestNode on PullRequest{number title url baseRefName headRefName headRefOid state isDraft mergedAt closedAt updatedAt isCrossRepository headRepository{name nameWithOwner}headRepositoryOwner{__typename login}}"#,
};
