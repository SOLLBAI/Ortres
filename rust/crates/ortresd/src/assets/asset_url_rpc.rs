#![allow(dead_code)]

//! `assets.createUrl` of `apps/server/src/ws.ts`: it finds the folder a resource is relative to,
//! then `issueAssetUrl`. A signed URL opens the file, and a media URL may carry a token: never log
//! the payload or the answer.

use std::future::Future;

use futures::future::BoxFuture;
use ortres_protocol::Failure;
use serde_json::Value;

use super::asset_access::AssetAccess;
use super::asset_access::contracts::{
    AssetAccessError, AssetAccessErrorTag, AssetCreateUrlResult, AssetResource,
};
use super::asset_access::issue_asset_url::{IssueAssetUrlInput, ProjectCheckout};
use crate::workspace_paths::path_is_absolute;

/// What `projectStore.findActiveByWorkspaceRoot` answers, as far as this method reads it.
pub struct ActiveProject {
    pub project_id: String,
    pub workspace_root: String,
    pub favicon_path: Option<String>,
}

/// What `projectCloneTracker.get` answers, as far as this method reads it.
pub struct CloneState {
    pub destination_path: String,
    pub done: bool,
}

/// What `threadManagement.getThreadRecords(threadId, [])` says of the thread.
pub struct ThreadFolder {
    pub project_id: String,
    pub worktree_path: Option<String>,
}

/// The reads the handler makes. A failure is the `cause`, already as `Schema.Defect` encodes it.
pub trait AssetContext: Send + Sync {
    fn find_active_by_workspace_root<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<ActiveProject>, Value>>;

    /// `projectCloneTracker.get`.
    fn clone_state<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<CloneState>, Value>>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadFolder, Value>>;

    /// `projectService.getById`, as the project's workspace root.
    fn get_by_id<'a>(&'a self, project_id: &'a str)
    -> BoxFuture<'a, Result<Option<String>, Value>>;
}

/// `issueAssetUrl`. The future is not asked to be `Send`: the compiler cannot show it for
/// `AssetAccess` behind a boxed future.
pub trait AssetUrls {
    fn issue_asset_url(
        &self,
        input: IssueAssetUrlInput,
    ) -> impl Future<Output = Result<AssetCreateUrlResult, AssetAccessError>>;
}

impl AssetUrls for AssetAccess {
    fn issue_asset_url(
        &self,
        input: IssueAssetUrlInput,
    ) -> impl Future<Output = Result<AssetCreateUrlResult, AssetAccessError>> {
        AssetAccess::issue_asset_url(self, input)
    }
}

/// `AssetCreateUrlInput`. `None` is a payload Node refuses.
pub fn read_create_url(payload: &Value) -> Option<AssetResource> {
    AssetResource::decode(payload.get("resource")?)
}

/// `requiredScopesForRpcCall` of `RpcAuthorization.ts`: a resource that names a file by its path
/// needs more than the method's scope in `rpc_scopes`.
pub fn required_scope(resource: &AssetResource) -> &'static str {
    let names_a_file = match resource {
        AssetResource::WorkspaceFile { .. }
        | AssetResource::MediaFile { .. }
        | AssetResource::DraftWorkspaceFile { .. } => true,
        AssetResource::NativeAppIcon { app } => app["_tag"] == "app-path",
        _ => false,
    };
    if names_a_file {
        "filesystem:read"
    } else {
        "orchestration:read"
    }
}

/// `isNetworkPath` of `packages/shared/src/path.ts`.
fn is_network_path(path: &str) -> bool {
    let mut characters = path.chars();
    let mut separator = || matches!(characters.next(), Some('\\' | '/'));
    separator() && separator()
}

async fn input_for(
    context: &impl AssetContext,
    resource: AssetResource,
) -> Result<IssueAssetUrlInput, AssetAccessError> {
    let resolution = |cause: Value| {
        AssetAccessError::with_cause(
            AssetAccessErrorTag::WorkspaceContextResolution,
            &resource,
            cause,
        )
    };
    let not_found =
        || AssetAccessError::new(AssetAccessErrorTag::WorkspaceContextNotFound, &resource);
    let mut workspace_root = None;
    let mut project_favicon_path = None;
    let mut project_checkout = None;
    match &resource {
        AssetResource::Attachment { .. }
        | AssetResource::NativeAppIcon { .. }
        | AssetResource::EnvironmentThemeBackground { .. }
        | AssetResource::ToolOutputImage { .. }
        | AssetResource::SourceControlMedia { .. } => {}
        // A network path is served only from the thread's project, looked up below.
        AssetResource::MediaFile { path, .. }
            if path_is_absolute(path) && !is_network_path(path) => {}
        AssetResource::DraftWorkspaceFile { cwd, .. } => workspace_root = Some(cwd.clone()),
        AssetResource::ProjectFavicon { cwd, .. } => {
            let project = context.find_active_by_workspace_root(cwd).await;
            let project = project.map_err(resolution)?.ok_or_else(not_found)?;
            // Clone projects precede their files; clients retry asset URLs after clone completion.
            let clone = context.clone_state(&project.project_id).await;
            if let Some(clone) = clone.map_err(resolution)?
                && clone.destination_path == project.workspace_root
            {
                project_checkout = Some(if clone.done {
                    ProjectCheckout::Cloned
                } else {
                    ProjectCheckout::Pending
                });
            }
            project_favicon_path = project.favicon_path.filter(|path| !path.is_empty());
        }
        AssetResource::WorkspaceFile { thread_id, .. }
        | AssetResource::MediaFile { thread_id, .. } => {
            let thread = context.get_thread_records(thread_id).await;
            let thread = thread.map_err(resolution)?;
            let project = context.get_by_id(&thread.project_id).await;
            let root = project.map_err(resolution)?.ok_or_else(not_found)?;
            workspace_root = Some(thread.worktree_path.unwrap_or(root));
        }
    }
    Ok(IssueAssetUrlInput {
        resource,
        workspace_root,
        project_favicon_path,
        project_checkout,
    })
}

/// `assets.createUrl`.
pub async fn create_url(
    context: &impl AssetContext,
    urls: &impl AssetUrls,
    resource: AssetResource,
) -> Result<Value, Failure> {
    let failed = |error: AssetAccessError| Failure::Fail(error.to_value());
    let input = input_for(context, resource).await.map_err(failed)?;
    let issued = urls.issue_asset_url(input).await.map_err(failed)?;
    Ok(issued.to_value())
}

#[cfg(test)]
#[path = "asset_url_rpc_tests.rs"]
mod tests;
