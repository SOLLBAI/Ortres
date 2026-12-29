#![allow(dead_code)]

//! `PullRequestProviderApi` (`packages/source-control-core/src/server/PullRequestProvider.ts`) as
//! the service calls it.
//!
//! The trait of that name in `server_pull_request_provider` is synchronous and no host implements
//! it. Inputs and answers here are the wire JSON of the TypeScript method, which keeps an explicit
//! null apart from an absent field where the Rust host types cannot.

use std::any::Any;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde_json::Value;

use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    UnavailableRequirement, VerifiedCredentialIdentity,
};

macro_rules! provider_methods {
    ($($variant:ident $name:literal,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum ProviderMethod { $($variant,)* }

        impl ProviderMethod {
            #[cfg(test)]
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// The TypeScript name, which errors carry as their operation.
            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $name,)* }
            }
        }
    };
}

provider_methods! {
    GetViewer "getViewer",
    GetRoutingIdentity "getRoutingIdentity",
    ListChangeRequests "listChangeRequests",
    ListChangeRequestsAcross "listChangeRequestsAcross",
    ListChangeRequestStats "listChangeRequestStats",
    GetChangeRequest "getChangeRequest",
    GetChangeRequestPreview "getChangeRequestPreview",
    GetChangeRequestChecks "getChangeRequestChecks",
    GetChangeRequestSummary "getChangeRequestSummary",
    GetChangeRequestStack "getChangeRequestStack",
    GetChangeRequestWatchFingerprint "getChangeRequestWatchFingerprint",
    GetChangeRequestActivity "getChangeRequestActivity",
    GetReviewThreadComments "getReviewThreadComments",
    GetViewerPermissions "getViewerPermissions",
    GetDiff "getDiff",
    GetDiffFilePaths "getDiffFilePaths",
    GetDiffFileContents "getDiffFileContents",
    GetFilesViewed "getFilesViewed",
    GetFileStats "getFileStats",
    SetFilesViewed "setFilesViewed",
    GetFileRevisions "getFileRevisions",
    RunAction "runAction",
    GetCheckLogs "getCheckLogs",
    RerunChecks "rerunChecks",
    UpdateChangeRequest "updateChangeRequest",
    Comment "comment",
    UpdateComment "updateComment",
    SubmitReview "submitReview",
    ListReviewerCandidates "listReviewerCandidates",
    SetReviewerRequest "setReviewerRequest",
    ListLabelCandidates "listLabelCandidates",
    SetLabels "setLabels",
    ListRepositoryLabels "listRepositoryLabels",
    SearchRepositoryAuthors "searchRepositoryAuthors",
    SearchRepositoryReferences "searchRepositoryReferences",
    ReplyToThread "replyToThread",
    SetReaction "setReaction",
    SetThreadResolution "setThreadResolution",
}

pub type ProviderAnswer = BoxFuture<'static, Result<Value, PullRequestProviderError>>;

/// What `withVerifiedCredential` hands to the operation it runs.
#[derive(Clone)]
pub struct VerifiedCredential {
    pub identity: VerifiedCredentialIdentity,
    /// `SourceControlRateLimit.CredentialScope` for the operation.
    pub credential_scope: String,
    /// The host's own request context, for its adapter to read back.
    pub context: Option<Arc<dyn Any + Send + Sync>>,
}

pub trait PullRequestProviderApi: Send + Sync {
    fn kind(&self) -> &str;

    /// `PullRequestCapabilities`.
    fn capabilities(&self) -> &Value;

    /// Whether the host has a `mergeMessageRewrite`.
    fn rewrites_merge_messages(&self) -> bool {
        false
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        None
    }

    /// Whether the host has a `repositoryKey` at all.
    fn keys_repositories(&self) -> bool {
        false
    }

    fn repository_key(&self, _canonical_key: &str) -> Option<String> {
        None
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        false
    }

    fn batches_reads(&self) -> bool {
        false
    }

    fn serves_host(&self, _host: &str) -> bool {
        true
    }

    /// Whether the TypeScript provider defines `method`.
    fn supports(&self, method: ProviderMethod) -> bool;

    /// Runs `method`; one that answers nothing answers null.
    fn call(&self, method: ProviderMethod, input: Value) -> ProviderAnswer;

    /// Forgets every read the provider holds, or those of `{ repository, number }`.
    fn forget_change_request_reads(&self, _scope: Option<Value>) -> BoxFuture<'static, ()> {
        Box::pin(std::future::ready(()))
    }

    /// `None` where the host has no event feed.
    fn change_request_events(&self, _input: Value) -> Option<BoxStream<'static, ()>> {
        None
    }

    /// Whether the host has a `withVerifiedCredential`.
    fn verifies_credentials(&self) -> bool {
        false
    }

    /// The first half of `withVerifiedCredential`: the operation then runs with the credential in
    /// `caller_context::verified_credential`.
    fn verify_credential(
        &self,
        _input: Value,
    ) -> BoxFuture<'static, Result<VerifiedCredential, PullRequestProviderError>> {
        let provider = self.kind().to_owned();
        Box::pin(async move {
            Err(PullRequestProviderError {
                provider,
                operation: "withVerifiedCredential".to_owned(),
                reason: "failed".to_owned(),
                detail: "This host cannot verify a credential.".to_owned(),
                retry_at: None,
                access_hint: None,
                cause: None,
            })
        })
    }
}
