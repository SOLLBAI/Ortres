//! `sourceControlMediaResponse` of `apps/server/src/assets`, for a server without Node: media that
//! a source control host gives only to who is signed in there.

use std::io;
use std::sync::{Arc, OnceLock};

use axum::body::Bytes;
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};

use super::asset_response::{AssetBody, AssetResponse, Chunks, SVG_CONTENT_SECURITY_POLICY};
use super::mime_types;
use crate::forge::source_control_core::server_driver::SourceControlMediaRequest;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::forge::source_control_github::server_git_hub_media_fetch::GitHubMediaFetch;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
use crate::server_source_control_provider::RepositoryIdentity;
use crate::source_control::source_control_services::SourceControlServices;

const FORWARDED_RESPONSE_HEADERS: [&str; 6] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "etag",
    "last-modified",
];

/// `None` when the fetch went nowhere a response could come from.
type Fetched = Result<Option<HttpResponse>, String>;
type FetchMedia =
    Box<dyn Fn(SourceControlMediaRequest) -> BoxFuture<'static, Fetched> + Send + Sync>;
type ResolveIdentity =
    Box<dyn Fn(String) -> BoxFuture<'static, Option<RepositoryIdentity>> + Send + Sync>;

pub struct SourceControlMedia {
    /// GitHub is the one host whose definition claims media.
    fetch: FetchMedia,
    identity: ResolveIdentity,
}

/// What a signed URL names.
pub struct MediaAsset {
    pub url: String,
    pub cwd: String,
    pub repository: Option<String>,
    pub remaining_ms: i64,
}

/// The request headers that go on to the host.
pub struct MediaRange {
    pub range: Option<String>,
    pub if_range: Option<String>,
}

/// One for the whole run, since it remembers the URLs that GitHub signed.
pub fn of(services: &SourceControlServices) -> &'static SourceControlMedia {
    static MEDIA: OnceLock<SourceControlMedia> = OnceLock::new();
    MEDIA.get_or_init(|| {
        let github = &services.github;
        let media = Arc::new(GitHubMediaFetch::make(
            Arc::clone(&github.credentials),
            Arc::clone(&github.rest),
            Arc::clone(&github.media_http_client),
        ));
        let identities = Arc::clone(&services.repository_identities);
        SourceControlMedia {
            fetch: Box::new(move |request| {
                let media = Arc::clone(&media);
                async move {
                    let context = GitHubRequestContext::default();
                    media.fetch_media(&context, &request).await
                }
                .boxed()
            }),
            identity: Box::new(move |cwd| {
                let identities = Arc::clone(&identities);
                async move { identities.resolve(&cwd, false).await }.boxed()
            }),
        }
    })
}

/// `MEDIA_CONTENT_TYPE_PATTERN`, for a type in lower case.
fn is_media(content_type: &str) -> bool {
    let subtype = ["image/", "video/", "audio/"]
        .iter()
        .find_map(|kind| content_type.strip_prefix(kind));
    subtype.is_some_and(super::asset_response::is_mime_token)
}

fn empty(status: u16, cache_control: String) -> AssetResponse {
    AssetResponse {
        status,
        headers: vec![
            ("cache-control", cache_control),
            ("x-content-type-options", "nosniff".to_owned()),
        ],
        body: AssetBody::Empty,
    }
}

/// `None` in `media` is a server that can ask no host.
pub async fn respond(
    media: Option<&SourceControlMedia>,
    definitions: &SourceControlDefinitionRegistry,
    asset: MediaAsset,
    range: MediaRange,
) -> AssetResponse {
    let remaining = asset.remaining_ms.div_euclid(1000);
    let cache_control = if remaining > 0 {
        format!("private, max-age={remaining}")
    } else {
        "private, no-store".to_owned()
    };
    let claimed = definitions
        .media_url(&asset.url)
        .map(|claimed| (claimed.definition.definition().kind.clone(), claimed.media));
    let (Some((kind, claimed)), Some(media)) = (claimed, media) else {
        return empty(404, cache_control);
    };
    let mut repository = asset.repository;
    // Clients that predate `repository` fall back to the repository checked out at `cwd`.
    if repository.is_none()
        && let Some(identity) = (media.identity)(asset.cwd).await
        && identity.provider.as_ref() == Some(&kind)
        && let (Some(owner), Some(name)) = (identity.owner, identity.name)
        && !owner.is_empty()
        && !name.is_empty()
    {
        repository = Some(format!("{owner}/{name}"));
    }
    let headers = [("range", range.range), ("if-range", range.if_range)];
    let request = SourceControlMediaRequest {
        url: asset.url,
        headers: headers
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), value?)))
            .collect(),
        repository,
    };
    let answer = match (media.fetch)(request).await {
        Ok(Some(answer)) => answer,
        Ok(None) => return empty(502, cache_control),
        Err(reason) => {
            tracing::warn!(kind, reason, "Failed to fetch source control media.");
            return empty(502, "private, no-store".to_owned());
        }
    };
    if answer.status >= 400 {
        let status = if answer.status >= 500 {
            502
        } else {
            answer.status
        };
        return empty(status, cache_control);
    }
    let told = answer.headers.get("content-type");
    let told = told.and_then(|told| told.split(';').next());
    let told = told.unwrap_or_default().trim().to_lowercase();
    let content_type = if is_media(&told) {
        told
    } else {
        let by_name = mime_types::get_type(&claimed.file_name);
        by_name.unwrap_or_default().to_lowercase()
    };
    if !is_media(&content_type) {
        return empty(415, cache_control);
    }
    let mut response = empty(answer.status, cache_control);
    for name in FORWARDED_RESPONSE_HEADERS {
        if let Some(value) = answer.headers.get(name) {
            response.set(name, value.clone());
        }
    }
    if content_type == "image/svg+xml" {
        response.set("content-security-policy", SVG_CONTENT_SECURITY_POLICY);
    }
    response.set("content-type", content_type);
    let chunks = answer
        .body
        .map(|chunk| chunk.map(Bytes::from).map_err(io::Error::other));
    response.body = AssetBody::Stream(Chunks(chunks.boxed()));
    response
}

#[cfg(test)]
#[path = "source_control_media_tests.rs"]
mod tests;
