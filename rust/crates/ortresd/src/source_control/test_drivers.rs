#![cfg(test)]
#![allow(dead_code, clippy::expect_used)]

//! `fakeSourceControlDriverInstance` from `@ortres/source-control-testing`: a driver entry whose
//! provider never answers.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;

use crate::forge::source_control_core::server_discovery::{
    SourceControlApiDiscoverySpec, SourceControlProviderDiscoverySpec,
};
use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance,
};
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, RepositoryIdentity, SourceControlLinkSubject, SourceControlProvider,
    SourceControlProviderContext, SourceControlProviderError, SourceControlProviderInfo,
    SourceControlRepositoryCloneUrls,
};
use crate::source_control::built_in_drivers::SourceControlDriverEntry;

type Answer<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

pub(crate) struct SilentProvider {
    pub kind: String,
    /// The host a linked subject is read from, for a provider that reads links.
    pub link: Option<&'static str>,
}

impl SourceControlProvider for SilentProvider {
    fn kind(&self) -> &str {
        &self.kind
    }

    /// Forgejo and Bitbucket name the identity after what `resolve_context` says of a server.
    fn refine_repository_identity(
        &self,
        identity: RepositoryIdentity,
        resolve_context: Arc<
            dyn Fn(
                    &str,
                    &SourceControlProviderContext,
                ) -> Answer<Option<SourceControlProviderContext>>
                + Send
                + Sync,
        >,
    ) -> Answer<RepositoryIdentity> {
        let kind = self.kind.clone();
        Box::pin(async move {
            if kind != "forgejo" && kind != "bitbucket" {
                return Ok(identity);
            }
            let context = SourceControlProviderContext {
                provider: SourceControlProviderInfo {
                    kind: "unknown".to_owned(),
                    name: "self-hosted.example.test".to_owned(),
                    base_url: "https://self-hosted.example.test".to_owned(),
                },
                remote_name: "origin".to_owned(),
                remote_url: "https://self-hosted.example.test/group/project.git".to_owned(),
                requested_host: None,
            };
            let served = resolve_context("/project", &context)
                .await?
                .map(|context| context.provider.kind);
            Ok(RepositoryIdentity {
                display_name: Some(format!("{kind} saw {}", served.unwrap_or_default())),
                ..identity
            })
        })
    }

    fn resolve_link(
        &self,
        _: &str,
        _: &reqwest::Url,
    ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
    {
        self.link.map(|host| -> Answer<SourceControlLinkSubject> {
            Box::pin(std::future::ready(Ok(SourceControlLinkSubject {
                title: format!("{host} subject"),
                body: None,
            })))
        })
    }

    fn list_change_requests(&self, _: ListChangeRequestsInput) -> Answer<Vec<ChangeRequest>> {
        Box::pin(std::future::pending())
    }

    fn get_change_request(&self, _: GetChangeRequestInput) -> Answer<ChangeRequest> {
        Box::pin(std::future::pending())
    }

    fn create_change_request(&self, _: CreateChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }

    fn get_repository_clone_urls(
        &self,
        _: GetRepositoryCloneUrlsInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        Box::pin(std::future::pending())
    }

    fn create_repository(
        &self,
        _: CreateRepositoryInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        Box::pin(std::future::pending())
    }

    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Answer<Option<String>> {
        Box::pin(std::future::pending())
    }

    fn checkout_change_request(&self, _: CheckoutChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }
}

fn definition(kind: &str) -> SourceControlDefinition {
    serde_json::from_value(json!({
        "kind": kind,
        "label": "GitHub",
        "pickerLabel": "GitHub",
        "icon": null,
        "changeRequest": {
            "shortLabel": "PR",
            "shortLabelWithArticle": "a PR",
            "singular": "pull request",
            "plural": "pull requests",
        },
        "repositoryPathHint": "owner/repo",
        "publicHost": "github.com",
        "publishDescription": "Your account",
    }))
    .expect("definition")
}

pub(crate) fn entry(kind: &str) -> SourceControlDriverEntry {
    SourceControlDriverEntry {
        driver: SourceControlDriver {
            kind: kind.to_owned(),
            definition: definition(kind),
            make: Arc::new(|_| Box::pin(std::future::pending())),
        },
        instance: SourceControlDriverInstance {
            source_control: Arc::new(SilentProvider {
                kind: kind.to_owned(),
                link: None,
            }),
            discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
                kind: kind.to_owned(),
                label: kind.to_owned(),
                install_hint: String::new(),
                probe_auth: Arc::new(|| Box::pin(std::future::pending())),
            }),
            pull_requests: None,
            issues: None,
            fetch_media: None,
            sign_in: None,
            is_repository_starred: None,
            star_repository: None,
        },
    }
}
