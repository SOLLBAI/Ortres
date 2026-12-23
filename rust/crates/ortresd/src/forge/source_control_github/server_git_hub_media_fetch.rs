#![allow(dead_code)]
//! Port of `packages/source-control-github/src/server/gitHubMediaFetch.ts`, with
//! `gitHubLfsMediaUrl` and `GITHUB_CREDENTIALED_MEDIA_HOSTS` of `../shared/gitHubMedia.ts`.

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;
use regex::Regex;
use reqwest::{Method, Url};
use serde_json::json;

use super::server_git_hub_credentials::{BoxFuture, GitHubCredential, GitHubCredentials, Redacted};
use super::server_git_hub_request_policy::GitHubRequestContext;
use super::server_git_hub_rest::{
    GitHubRest, GitHubRestInput, GitHubRestResponse, HttpClient, HttpRequest, HttpResponse,
};
use crate::forge::source_control_core::server_driver::SourceControlMediaRequest;

const RAW_HOST: &str = "raw.githubusercontent.com";
const LFS_HOST: &str = "media.githubusercontent.com";
const GITHUB_CREDENTIALED_MEDIA_HOSTS: [&str; 4] =
    ["github.com", "www.github.com", RAW_HOST, LFS_HOST];
const MAX_REDIRECTS: usize = 3;
/// GitHub's signed upload links last about five minutes.
const SIGNED_URL_CACHE_TTL_MS: f64 = 4.0 * 60_000.0;
const SIGNED_URL_CACHE_MAX_ENTRIES: usize = 64;

type Pattern = LazyLock<Option<Regex>>;

static MEDIA_CONTENT_TYPE_PATTERN: Pattern =
    LazyLock::new(|| Regex::new(r"(?i-u)^(?:image|video|audio)/[\w!#$&^.+-]+$").ok());
static ATTACHMENT_PATH_PATTERN: Pattern = LazyLock::new(|| {
    Regex::new(
        r"^/(?:user-attachments/assets/[A-Za-z0-9_-]+|[^/]+/[^/]+/assets/[0-9]+/[A-Za-z0-9_-]+)$",
    )
    .ok()
});
static LEGACY_ATTACHMENT_REPOSITORY_PATTERN: Pattern =
    LazyLock::new(|| Regex::new(r"^/([^/]+/[^/]+)/assets/").ok());
static REPOSITORY_PATTERN: Pattern =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").ok());
static IMAGE_SOURCE_PATTERN: Pattern = LazyLock::new(|| {
    Regex::new(
        r#"(?i)<img\b[^>]*\ssrc\s*=\s*(?:"([^\n\r\u{2028}\u{2029}]*?)"|'([^\n\r\u{2028}\u{2029}]*?)')"#,
    )
    .ok()
});

fn matches(pattern: &Pattern, text: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(text))
}

fn has_no_user_info(url: &Url) -> bool {
    url.username().is_empty() && url.password().unwrap_or_default().is_empty()
}

/// Everything a redirect leads to — the presigned object stores GitHub hands assets off to —
/// authorizes with its own signature, and some of them reject a request that also carries a
/// bearer token.
fn is_credentialed_host(url: &str) -> bool {
    Url::parse(url).is_ok_and(|target| {
        target.scheme() == "https"
            && target.port().is_none()
            && target
                .host_str()
                .is_some_and(|host| GITHUB_CREDENTIALED_MEDIA_HOSTS.contains(&host))
    })
}

/// Where GitHub serves a Git LFS object; a raw read of an LFS-tracked file returns its pointer.
fn git_hub_lfs_media_url(raw_url: &str) -> Option<String> {
    let url = Url::parse(raw_url).ok()?;
    if url.scheme() != "https" || url.host_str() != Some(RAW_HOST) {
        return None;
    }
    let search = match url.query() {
        Some(query) if !query.is_empty() => format!("?{query}"),
        _ => String::new(),
    };
    Some(format!("https://{LFS_HOST}/media{}{search}", url.path()))
}

fn content_type_of(response: &HttpResponse) -> String {
    response
        .headers
        .get("content-type")
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_lowercase())
        .unwrap_or_default()
}

fn is_media(response: &HttpResponse) -> bool {
    matches!(response.status, 200 | 206)
        && matches(&MEDIA_CONTENT_TYPE_PATTERN, &content_type_of(response))
}

/// The repository an upload has to be rendered in, or `None` when it is not an upload.
fn upload_repository(request: &SourceControlMediaRequest) -> Option<String> {
    let target = Url::parse(&request.url).ok()?;
    if target.scheme() != "https"
        || target.host_str() != Some("github.com")
        || target.port().is_some()
        || !has_no_user_info(&target)
        || !matches(&ATTACHMENT_PATH_PATTERN, target.path())
    {
        return None;
    }
    // A legacy upload names its repository; one the caller supplies cannot override that.
    let named = LEGACY_ATTACHMENT_REPOSITORY_PATTERN
        .as_ref()
        .and_then(|pattern| pattern.captures(target.path()))
        .and_then(|captures| captures.get(1))
        .map(|repository| repository.as_str().to_string());
    // An unusable explicit context must not fall back to an unrelated checkout.
    named
        .or_else(|| request.repository.clone())
        .filter(|repository| matches(&REPOSITORY_PATTERN, repository))
}

fn signed_url_in(html: &str) -> Option<String> {
    IMAGE_SOURCE_PATTERN
        .as_ref()?
        .captures_iter(html)
        .find_map(|captures| {
            let source = captures.get(1).or_else(|| captures.get(2))?.as_str();
            let signed = Url::parse(&source.replace("&amp;", "&")).ok()?;
            let has_token = signed
                .query_pairs()
                .find(|(name, _)| name == "jwt")
                .is_some_and(|(_, token)| !token.is_empty());
            (signed.scheme() == "https"
                && signed.host_str() == Some("private-user-images.githubusercontent.com")
                && signed.port().is_none()
                && has_no_user_info(&signed)
                && has_token)
                .then(|| signed.to_string())
        })
}

/// `GitHubCredentials.get("github.com")`, `None` when signed out.
type CredentialLookup = Box<dyn Fn() -> BoxFuture<'static, Option<GitHubCredential>> + Send + Sync>;
/// `GitHubRest.rest`, `None` when the request failed.
type RestRequest = Box<
    dyn Fn(GitHubRequestContext, GitHubRestInput) -> BoxFuture<'static, Option<GitHubRestResponse>>
        + Send
        + Sync,
>;

/// The signed-in account's fingerprint, the repository and the upload's URL.
type CacheKey = (String, String, String);

struct SignedUrl {
    at: f64,
    url: String,
}

pub struct GitHubMediaFetch {
    credential: CredentialLookup,
    rest: RestRequest,
    http_client: HttpClient,
    now: Box<dyn Fn() -> f64 + Send + Sync>,
    signed_urls: Mutex<IndexMap<CacheKey, SignedUrl>>,
}

impl GitHubMediaFetch {
    /// `make`. `http_client` must follow no redirects itself (`reqwest_http` over
    /// `redirect::Policy::none()`, not `fetch_http_client`), or the token leaves GitHub.
    pub fn make(
        credentials: Arc<GitHubCredentials>,
        rest: Arc<GitHubRest>,
        http_client: HttpClient,
    ) -> Self {
        Self {
            // Both media hosts are served by github.com's account, which is the host `gh` stores
            // it under. Read on every fetch, so media loads as soon as the user signs in.
            credential: Box::new(move || {
                let credentials = Arc::clone(&credentials);
                Box::pin(async move { credentials.get("github.com").await.ok() })
            }),
            rest: Box::new(move |context, input| {
                let rest = Arc::clone(&rest);
                Box::pin(async move { rest.rest(&context, input).await.ok() })
            }),
            http_client,
            now: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
            }),
            signed_urls: Mutex::default(),
        }
    }

    fn cached(&self, key: &CacheKey, now: f64) -> Option<String> {
        self.signed_urls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .filter(|cached| now - cached.at < SIGNED_URL_CACHE_TTL_MS)
            .map(|cached| cached.url.clone())
    }

    fn forget(&self, key: &CacheKey) {
        self.signed_urls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shift_remove(key);
    }

    fn remember(&self, key: CacheKey, signed: SignedUrl) {
        let mut signed_urls = self
            .signed_urls
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if signed_urls.len() >= SIGNED_URL_CACHE_MAX_ENTRIES {
            signed_urls.shift_remove_index(0);
        }
        signed_urls.insert(key, signed);
    }

    async fn fetch_following_redirects(
        &self,
        url: &str,
        request: &SourceControlMediaRequest,
        token: Option<&Redacted>,
    ) -> Result<Option<HttpResponse>, String> {
        let mut target = url.to_string();
        let mut hop = 0;
        loop {
            let mut headers: Vec<(String, String)> = request
                .headers
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
                .collect();
            let mut set = |name: &str, value: String| {
                headers.retain(|(existing, _)| existing != name);
                headers.push((name.to_string(), value));
            };
            // The bytes are streamed straight through, so never let an encoding layer in.
            set("accept-encoding", "identity".to_string());
            if let Some(token) = token.filter(|_| is_credentialed_host(&target)) {
                set("authorization", format!("Bearer {}", token.value()));
            }
            let response = (self.http_client)(HttpRequest {
                method: Method::GET,
                url: target.clone(),
                headers,
                body: None,
            })
            .await?;
            if !(300..400).contains(&response.status) {
                return Ok(Some(response));
            }
            let location = response
                .headers
                .get("location")
                .filter(|location| !location.is_empty() && hop < MAX_REDIRECTS);
            let next = location.and_then(|location| Url::parse(&target).ok()?.join(location).ok());
            match next {
                Some(next) if next.scheme() == "https" && has_no_user_info(&next) => {
                    target = next.to_string();
                    hop += 1;
                }
                _ => return Ok(None),
            }
        }
    }

    /// An organization with SAML SSO answers a token-authenticated upload request with its sign-in
    /// page. Rendering the link as markdown in the repository's context hands back a signed URL.
    async fn render_signed_url(
        &self,
        context: &GitHubRequestContext,
        url: &str,
        repository: &str,
    ) -> Option<String> {
        let rendered = (self.rest)(
            context.clone(),
            GitHubRestInput {
                host: "github.com".to_string(),
                operation: "renderMarkdown".to_string(),
                method: Some(Method::POST),
                path: "markdown".to_string(),
                accept: Some("text/html".to_string()),
                body: Some(json!({
                    "text": format!("![]({url})"),
                    "mode": "gfm",
                    "context": repository,
                })),
                ..GitHubRestInput::default()
            },
        )
        .await?;
        if rendered.status != 200 || rendered.truncated {
            return None;
        }
        signed_url_in(&rendered.body)
    }

    /// `fetchMedia`. `None` when the fetch went nowhere a response could come from, such as a
    /// redirect loop.
    pub async fn fetch_media(
        &self,
        context: &GitHubRequestContext,
        request: &SourceControlMediaRequest,
    ) -> Result<Option<HttpResponse>, String> {
        let signed_in = (self.credential)().await;
        let upload = signed_in.as_ref().and_then(|signed_in| {
            let repository = upload_repository(request)?;
            Some((
                signed_in.fingerprint.clone(),
                repository,
                request.url.clone(),
            ))
        });
        let token = signed_in.as_ref().map(|signed_in| &signed_in.token);
        let now = (self.now)();
        let cached = upload.as_ref().and_then(|key| self.cached(key, now));
        let response = if let (Some(key), Some(cached)) = (&upload, cached) {
            let response = self
                .fetch_following_redirects(&cached, request, None)
                .await?;
            if response
                .as_ref()
                .is_none_or(|response| response.status >= 400)
            {
                self.forget(key);
            }
            // A signed URL can expire before its TTL; only then is a fresh one worth rendering.
            if response
                .as_ref()
                .is_none_or(|response| response.status != 403)
            {
                return Ok(response);
            }
            response
        } else {
            if let Some(key) = &upload {
                self.forget(key);
            }
            let response = self
                .fetch_following_redirects(&request.url, request, token)
                .await?;
            let content_type = response.as_ref().map(content_type_of);
            if content_type.as_deref() == Some("text/plain")
                && let Some(lfs_url) = git_hub_lfs_media_url(&request.url)
            {
                let lfs = self
                    .fetch_following_redirects(&lfs_url, request, token)
                    .await?;
                if lfs.as_ref().is_some_and(is_media) {
                    return Ok(lfs);
                }
            }
            if content_type.as_deref() != Some("text/html") {
                return Ok(response);
            }
            response
        };
        let Some(key) = upload else {
            return Ok(response);
        };
        let Some(signed) = self.render_signed_url(context, &request.url, &key.1).await else {
            return Ok(response);
        };
        let media = self
            .fetch_following_redirects(&signed, request, None)
            .await?;
        if media.as_ref().is_some_and(is_media) {
            // The render can run under another account if the user switched mid-request.
            let current = (self.credential)().await;
            if current.is_some_and(|current| current.fingerprint == key.0) {
                self.remember(
                    key,
                    SignedUrl {
                        at: now,
                        url: signed,
                    },
                );
            }
        }
        Ok(media)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::super::server_git_hub_credentials::GitHubCredentialSource;
    use super::*;

    const PR_REPOSITORY: &str = "enterprise/private";

    fn credential(token: &str, fingerprint: &str) -> GitHubCredential {
        GitHubCredential {
            host: "github.com".to_string(),
            token: Redacted::make(token.to_string()),
            source: GitHubCredentialSource::Gh,
            fingerprint: fingerprint.to_string(),
        }
    }

    fn signed_in() -> CredentialLookup {
        Box::new(|| Box::pin(async { Some(credential("signed-in", "fingerprint")) }))
    }

    fn no_rest() -> RestRequest {
        Box::new(|_, _| panic!("no REST request expected"))
    }

    fn response(status: u16, headers: &[(&str, &str)], body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: futures::stream::iter([Ok(body.as_bytes().to_vec())]).boxed(),
        }
    }

    fn http(respond: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> HttpClient {
        Arc::new(move |request| {
            let answer = respond(&request);
            Box::pin(async move { Ok(answer) })
        })
    }

    fn header(request: &HttpRequest, name: &str) -> Option<String> {
        request
            .headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.clone())
    }

    fn host(request: &HttpRequest) -> String {
        Url::parse(&request.url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string()
    }

    fn media_fetch(
        credential: CredentialLookup,
        rest: RestRequest,
        http_client: HttpClient,
    ) -> GitHubMediaFetch {
        GitHubMediaFetch {
            credential,
            rest,
            http_client,
            now: Box::new(|| 0.0),
            signed_urls: Mutex::default(),
        }
    }

    fn request(
        url: &str,
        range: Option<&str>,
        repository: Option<&str>,
    ) -> SourceControlMediaRequest {
        SourceControlMediaRequest {
            url: url.to_string(),
            headers: range
                .map(|range| BTreeMap::from([("range".to_string(), range.to_string())]))
                .unwrap_or_default(),
            repository: repository.map(str::to_string),
        }
    }

    async fn fetch(
        media: &GitHubMediaFetch,
        request: &SourceControlMediaRequest,
    ) -> Option<HttpResponse> {
        media
            .fetch_media(&GitHubRequestContext::default(), request)
            .await
            .unwrap()
    }

    async fn status(media: &GitHubMediaFetch, request: &SourceControlMediaRequest) -> Option<u16> {
        fetch(media, request).await.map(|response| response.status)
    }

    #[derive(Debug, PartialEq)]
    struct Sent {
        url: String,
        authorization: Option<String>,
        range: Option<String>,
    }

    #[derive(Default)]
    struct SsoState {
        account: String,
        expired: HashSet<String>,
        rendered: Vec<GitHubRestInput>,
        signed_urls: Vec<String>,
        requests: Vec<Sent>,
    }

    struct Sso {
        media: GitHubMediaFetch,
        state: Arc<Mutex<SsoState>>,
        clock: Arc<AtomicU64>,
    }

    /// An SSO organization: the upload URL answers with a sign-in page, a rendered signed URL with
    /// bytes.
    fn sso_fixture(upload_url: &str) -> Sso {
        let state = Arc::new(Mutex::new(SsoState {
            account: "account-a".to_string(),
            ..SsoState::default()
        }));
        let clock = Arc::new(AtomicU64::new(0));
        let accounts = Arc::clone(&state);
        let renders = Arc::clone(&state);
        let sends = Arc::clone(&state);
        let (rendered_url, sent_url) = (upload_url.to_string(), upload_url.to_string());
        let mut media = media_fetch(
            Box::new(move || {
                let account = accounts.lock().unwrap().account.clone();
                Box::pin(async move { Some(credential(&account, &account)) })
            }),
            Box::new(move |_, input| {
                let mut state = renders.lock().unwrap();
                let in_repository = input
                    .body
                    .as_ref()
                    .and_then(|body| body.get("context"))
                    .and_then(Value::as_str)
                    == Some(PR_REPOSITORY);
                state.rendered.push(input);
                let signed = format!(
                    "https://private-user-images.githubusercontent.com/1/upload.mp4?jwt={}-{}&x=1",
                    state.account,
                    state.rendered.len()
                );
                let source = if in_repository {
                    state.signed_urls.push(signed.clone());
                    signed.replace('&', "&amp;")
                } else {
                    rendered_url.clone()
                };
                Box::pin(async move {
                    Some(GitHubRestResponse {
                        status: 200,
                        headers: HashMap::new(),
                        body: format!(r#"<p><img src="{source}" alt=""></p>"#),
                        truncated: false,
                        invalid_utf8: false,
                    })
                })
            }),
            http(move |request| {
                let mut state = sends.lock().unwrap();
                let range = header(request, "range");
                state.requests.push(Sent {
                    url: request.url.clone(),
                    authorization: header(request, "authorization"),
                    range: range.clone(),
                });
                if request.url == sent_url {
                    return response(
                        200,
                        &[("content-type", "text/html; charset=utf-8")],
                        "<html>Sign in with SSO</html>",
                    );
                }
                assert!(state.signed_urls.contains(&request.url));
                let status = if state.expired.contains(&request.url) {
                    403
                } else if range.is_some() {
                    206
                } else {
                    200
                };
                response(status, &[("content-type", "video/mp4")], "")
            }),
        );
        let time = Arc::clone(&clock);
        media.now = Box::new(move || time.load(Ordering::SeqCst) as f64);
        Sso {
            media,
            state,
            clock,
        }
    }

    #[tokio::test]
    async fn loads_private_media_immediately_after_login_with_the_github_credential() {
        let lookups = Arc::new(AtomicUsize::new(0));
        let authorizations = Arc::new(Mutex::new(Vec::new()));
        let (counted, seen) = (Arc::clone(&lookups), Arc::clone(&authorizations));
        let media = media_fetch(
            Box::new(move || {
                let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                Box::pin(async move { (!first).then(|| credential("signed-in", "fingerprint")) })
            }),
            no_rest(),
            http(move |request| {
                let authorization = header(request, "authorization");
                let status = if authorization.is_some() { 200 } else { 404 };
                seen.lock().unwrap().push(authorization);
                response(status, &[("content-type", "image/png")], "")
            }),
        );
        let request = request(
            "https://raw.githubusercontent.com/owner/repo/main/shot.png",
            None,
            None,
        );
        assert_eq!(status(&media, &request).await, Some(404));
        assert_eq!(status(&media, &request).await, Some(200));
        assert_eq!(status(&media, &request).await, Some(200));
        assert_eq!(lookups.load(Ordering::SeqCst), 3);
        let bearer = Some("Bearer signed-in".to_string());
        assert_eq!(
            *authorizations.lock().unwrap(),
            [None, bearer.clone(), bearer]
        );
    }

    #[tokio::test]
    async fn serves_a_git_lfs_files_object_not_the_pointer_a_raw_read_returns() {
        let object = "\u{89}PNG real object bytes";
        let oid = "5a8f16132efe3eb67a8dea335571beac2745147010dabcedde78dbe708e6bccd";
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
            object.chars().count()
        );
        let media = media_fetch(
            signed_in(),
            no_rest(),
            http(move |request| {
                let url = Url::parse(&request.url).unwrap();
                match url.host_str().unwrap() {
                    "raw.githubusercontent.com" => response(
                        200,
                        &[("content-type", "text/plain; charset=utf-8")],
                        &pointer,
                    ),
                    "media.githubusercontent.com" | "lfs.example.com" => {
                        response(200, &[("content-type", "image/png")], object)
                    }
                    _ if url.path().ends_with(".git/info/lfs/objects/batch") => response(
                        200,
                        &[("content-type", "application/vnd.git-lfs+json")],
                        &json!({
                            "objects": [{
                                "oid": oid,
                                "size": object.chars().count(),
                                "actions": {
                                    "download": { "href": format!("https://lfs.example.com/{oid}") },
                                },
                            }],
                        })
                        .to_string(),
                    ),
                    _ => response(404, &[], ""),
                }
            }),
        );
        let answer = fetch(
            &media,
            &request(
                "https://raw.githubusercontent.com/owner/repo/HEAD/art/background.png",
                None,
                None,
            ),
        )
        .await
        .unwrap();
        assert_eq!(answer.status, 200);
        let chunks: Vec<_> = answer.body.collect().await;
        let bytes: Vec<u8> = chunks.into_iter().flat_map(Result::unwrap).collect();
        assert_eq!(String::from_utf8(bytes).unwrap(), object);
    }

    #[tokio::test]
    async fn keeps_the_credential_off_the_object_store_a_redirect_hands_the_media_to() {
        let authorizations = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&authorizations);
        let media = media_fetch(
            signed_in(),
            no_rest(),
            http(move |request| {
                let host = host(request);
                let redirects = host == "github.com";
                assert_eq!(
                    header(request, "accept-encoding").as_deref(),
                    Some("identity")
                );
                seen.lock()
                    .unwrap()
                    .push((host, header(request, "authorization")));
                if redirects {
                    response(
                        302,
                        &[("location", "https://objects.example.com/signed")],
                        "",
                    )
                } else {
                    response(200, &[], "")
                }
            }),
        );
        let request = request(
            "https://github.com/user-attachments/assets/1a1842fb",
            Some("bytes=0-1"),
            None,
        );
        assert_eq!(status(&media, &request).await, Some(200));
        assert_eq!(
            *authorizations.lock().unwrap(),
            [
                (
                    "github.com".to_string(),
                    Some("Bearer signed-in".to_string())
                ),
                ("objects.example.com".to_string(), None),
            ]
        );
    }

    #[tokio::test]
    async fn renders_sso_uploads_in_the_pr_repository_and_reuses_the_signed_url_for_a_range() {
        let url = "https://github.com/user-attachments/assets/explicit-pr-context";
        let fixture = sso_fixture(url);
        assert_eq!(
            status(&fixture.media, &request(url, None, Some(PR_REPOSITORY))).await,
            Some(200)
        );
        let ranged = request(url, Some("bytes=2-5"), Some(PR_REPOSITORY));
        assert_eq!(status(&fixture.media, &ranged).await, Some(206));
        let state = fixture.state.lock().unwrap();
        assert_eq!(state.rendered.len(), 1);
        let rendered = &state.rendered[0];
        assert_eq!(rendered.host, "github.com");
        assert_eq!(rendered.method, Some(Method::POST));
        assert_eq!(rendered.path, "markdown");
        assert_eq!(rendered.accept.as_deref(), Some("text/html"));
        assert_eq!(
            rendered.body,
            Some(json!({ "text": format!("![]({url})"), "mode": "gfm", "context": PR_REPOSITORY }))
        );
        let signed = &state.signed_urls[0];
        assert_eq!(
            state.requests,
            [
                Sent {
                    url: url.to_string(),
                    authorization: Some("Bearer account-a".to_string()),
                    range: None,
                },
                Sent {
                    url: signed.clone(),
                    authorization: None,
                    range: None,
                },
                Sent {
                    url: signed.clone(),
                    authorization: None,
                    range: Some("bytes=2-5".to_string()),
                },
            ]
        );
    }

    #[tokio::test]
    async fn renders_a_legacy_upload_in_the_repository_its_path_names() {
        let url = format!("https://github.com/{PR_REPOSITORY}/assets/123/legacy");
        let fixture = sso_fixture(&url);
        assert_eq!(
            status(
                &fixture.media,
                &request(&url, None, Some("personal/unrelated"))
            )
            .await,
            Some(200)
        );
        let bodies: Vec<_> = fixture
            .state
            .lock()
            .unwrap()
            .rendered
            .iter()
            .map(|input| input.body.clone().unwrap())
            .collect();
        assert_eq!(
            bodies,
            [json!({ "text": format!("![]({url})"), "mode": "gfm", "context": PR_REPOSITORY })]
        );
    }

    #[tokio::test]
    async fn renders_a_fresh_signed_url_after_an_account_switch_early_expiry_or_its_ttl() {
        let url = "https://github.com/user-attachments/assets/cache-lifecycle";
        let Sso {
            media,
            state,
            clock,
        } = sso_fixture(url);
        let request = request(url, None, Some(PR_REPOSITORY));
        fetch(&media, &request).await;
        state.lock().unwrap().account = "account-b".to_string();
        fetch(&media, &request).await;
        assert_eq!(state.lock().unwrap().rendered.len(), 2);

        {
            let mut state = state.lock().unwrap();
            let last = state.signed_urls.last().unwrap().clone();
            state.expired.insert(last);
        }
        assert_eq!(status(&media, &request).await, Some(200));
        assert_eq!(state.lock().unwrap().rendered.len(), 3);

        clock.fetch_add(6 * 60_000, Ordering::SeqCst);
        fetch(&media, &request).await;
        let state = state.lock().unwrap();
        assert_eq!(state.rendered.len(), 4);
        assert_eq!(
            state.requests.last().map(|sent| &sent.url),
            state.signed_urls.last()
        );
    }

    #[tokio::test]
    async fn gives_up_on_a_redirect_loop_and_on_a_redirect_off_https() {
        let media = |location: &'static str, sent: Arc<AtomicUsize>| {
            media_fetch(
                signed_in(),
                no_rest(),
                http(move |_| {
                    sent.fetch_add(1, Ordering::SeqCst);
                    response(302, &[("location", location)], "")
                }),
            )
        };
        let request = request("https://github.com/a/b/x.png", None, None);
        for (location, hops) in [
            ("/again", MAX_REDIRECTS + 1),
            ("", 1),
            ("http://github.com/x", 1),
            ("https://user@github.com/x", 1),
        ] {
            let sent = Arc::new(AtomicUsize::new(0));
            let media = media(location, Arc::clone(&sent));
            assert_eq!(status(&media, &request).await, None, "{location}");
            assert_eq!(sent.load(Ordering::SeqCst), hops, "{location}");
        }
    }

    #[test]
    fn sends_the_credential_to_plain_https_github_hosts_only() {
        for url in [
            "https://github.com/x",
            "https://WWW.github.com:443/x",
            "https://raw.githubusercontent.com/x",
            "https://media.githubusercontent.com/x",
        ] {
            assert!(is_credentialed_host(url), "{url}");
        }
        for url in [
            "http://github.com/x",
            "https://github.com:8443/x",
            "https://github.com.example.com/x",
            "https://objects.githubusercontent.com/x",
            "nonsense",
        ] {
            assert!(!is_credentialed_host(url), "{url}");
        }
    }

    #[test]
    fn names_a_repository_for_uploads_only() {
        let of = |url: &str, repository: Option<&str>| {
            upload_repository(&request(url, None, repository))
        };
        let upload = "https://github.com/user-attachments/assets/ab-1";
        assert_eq!(of(upload, Some("a/b")), Some("a/b".to_string()));
        assert_eq!(of(upload, Some("a/b/c")), None);
        assert_eq!(of(upload, None), None);
        assert_eq!(
            of("https://github.com/a/b/blob/main/x.png", Some("a/b")),
            None
        );
        assert_eq!(
            of(
                "https://user@github.com/user-attachments/assets/ab-1",
                Some("a/b")
            ),
            None
        );
    }

    #[tokio::test]
    async fn keeps_at_most_64_signed_urls_and_drops_the_oldest() {
        let media = media_fetch(signed_in(), no_rest(), http(|_| response(200, &[], "")));
        let key = |index: usize| {
            (
                "account".to_string(),
                "a/b".to_string(),
                format!("https://github.com/{index}"),
            )
        };
        for index in 0..=SIGNED_URL_CACHE_MAX_ENTRIES {
            let url = index.to_string();
            media.remember(key(index), SignedUrl { at: 0.0, url });
        }
        assert_eq!(media.cached(&key(0), 0.0), None);
        assert_eq!(media.cached(&key(1), 0.0), Some("1".to_string()));
        assert_eq!(media.cached(&key(1), SIGNED_URL_CACHE_TTL_MS), None);
    }
}
