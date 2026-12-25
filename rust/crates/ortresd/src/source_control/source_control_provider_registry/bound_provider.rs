#![allow(dead_code)]

//! `unsupportedProvider` and `bindProviderContext`.

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    HeadBranchProbeInput, HeadBranchProbeResult, ListChangeRequestsInput,
    PrivateChangeRequestRemote, PrivateChangeRequestRemoteInput, ReadChangeRequestTemplateInput,
    RepositoryIdentity, SourceControlLinkSubject, SourceControlProvider,
    SourceControlProviderContext, SourceControlProviderError, SourceControlRepositoryCloneUrls,
    transport_safe_source_control_error_value,
};

type ResolveContext = dyn Fn(
        &str,
        &SourceControlProviderContext,
    ) -> BoxFuture<
        'static,
        Result<Option<SourceControlProviderContext>, SourceControlProviderError>,
    > + Send
    + Sync;

/// Unknown hosts, and hosts whose forge a feature flag leaves out, have no readable change
/// requests; listing returns none to avoid poll warnings on every refresh.
pub(super) struct UnsupportedProvider(pub(super) String);

impl UnsupportedProvider {
    fn refuse<T: Send + 'static>(
        &self,
        operation: &str,
        cwd: String,
        reference: Option<&str>,
        repository: Option<&str>,
    ) -> BoxFuture<'static, Result<T, SourceControlProviderError>> {
        let error = SourceControlProviderError {
            provider: self.0.clone(),
            operation: operation.to_owned(),
            cwd,
            command: None,
            repository: repository.map(transport_safe_source_control_error_value),
            reference: reference.map(transport_safe_source_control_error_value),
            detail: format!("No {} source control provider is registered.", self.0),
            cause: None,
        };
        Box::pin(async move { Err(error) })
    }
}

/// A provider that reads the checkout's context wherever a call names none.
pub(super) struct BoundProvider {
    pub(super) provider: Arc<dyn SourceControlProvider>,
    pub(super) context: SourceControlProviderContext,
}

impl SourceControlProvider for UnsupportedProvider {
    fn kind(&self) -> &str {
        &self.0
    }

    fn list_change_requests(
        &self,
        _: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>> {
        self.refuse("getChangeRequest", input.cwd, Some(&input.reference), None)
    }

    fn create_change_request(
        &self,
        input: CreateChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        self.refuse(
            "createChangeRequest",
            input.cwd,
            Some(&input.head_selector),
            None,
        )
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        self.refuse(
            "getRepositoryCloneUrls",
            input.cwd,
            None,
            Some(&input.repository),
        )
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        self.refuse("createRepository", input.cwd, None, Some(&input.repository))
    }

    fn get_default_branch(
        &self,
        input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        self.refuse("getDefaultBranch", input.cwd, None, None)
    }

    fn checkout_change_request(
        &self,
        input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        self.refuse(
            "checkoutChangeRequest",
            input.cwd,
            Some(&input.reference),
            None,
        )
    }
}

impl SourceControlProvider for BoundProvider {
    fn kind(&self) -> &str {
        self.provider.kind()
    }

    fn head_branch_probe(&self, input: HeadBranchProbeInput) -> Option<HeadBranchProbeResult> {
        self.provider.head_branch_probe(input)
    }

    fn read_change_request_template(
        &self,
        input: ReadChangeRequestTemplateInput,
    ) -> Option<BoxFuture<'static, Option<String>>> {
        self.provider.read_change_request_template(input)
    }

    fn repository_name_from_remote_url(&self, url: &str) -> Option<Option<String>> {
        self.provider.repository_name_from_remote_url(url)
    }

    fn refine_repository_identity(
        &self,
        identity: RepositoryIdentity,
        resolve_context: Arc<ResolveContext>,
    ) -> BoxFuture<'static, Result<RepositoryIdentity, SourceControlProviderError>> {
        self.provider
            .refine_repository_identity(identity, resolve_context)
    }

    fn resolve_remote_web_host(
        &self,
        cwd: String,
        context: SourceControlProviderContext,
        resolve_context: Arc<ResolveContext>,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        self.provider
            .resolve_remote_web_host(cwd, context, resolve_context)
    }

    fn resolve_link(
        &self,
        cwd: &str,
        url: &reqwest::Url,
    ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
    {
        self.provider.resolve_link(cwd, url)
    }

    fn creates_change_requests_in(
        &self,
        cwd: String,
        context: SourceControlProviderContext,
        repository: Option<String>,
    ) -> BoxFuture<'static, Result<bool, SourceControlProviderError>> {
        self.provider
            .creates_change_requests_in(cwd, context, repository)
    }

    fn record_branch_base(
        &self,
        cwd: String,
        branch: String,
        base_branch: String,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        self.provider.record_branch_base(cwd, branch, base_branch)
    }

    fn creates_draft_change_requests(&self) -> bool {
        self.provider.creates_draft_change_requests()
    }

    fn private_change_request_remote(
        &self,
        mut input: PrivateChangeRequestRemoteInput,
    ) -> Option<BoxFuture<'static, Result<PrivateChangeRequestRemote, SourceControlProviderError>>>
    {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.private_change_request_remote(input)
    }

    fn list_change_requests(
        &self,
        mut input: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>> {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.list_change_requests(input)
    }

    fn get_change_request(
        &self,
        mut input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>> {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.get_change_request(input)
    }

    fn create_change_request(
        &self,
        mut input: CreateChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.create_change_request(input)
    }

    fn get_repository_clone_urls(
        &self,
        mut input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.get_repository_clone_urls(input)
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        self.provider.create_repository(input)
    }

    fn get_default_branch(
        &self,
        mut input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.get_default_branch(input)
    }

    fn checkout_change_request(
        &self,
        mut input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        input.context.get_or_insert_with(|| self.context.clone());
        self.provider.checkout_change_request(input)
    }
}
