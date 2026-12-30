#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketApi.ts` lines 618–1107: sending
//! requests and the first `BitbucketApi` methods. `locator` adds the methods after them.

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_shared::js_text::js_trim;
use reqwest::{Method, Url};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::raw_bitbucket_branching_model_schema::{
    BitbucketApiMethod, BitbucketApiRequestInput, BitbucketApiRequestOutput, BitbucketCredential,
    BitbucketCredentialSettings, BitbucketRepositoryLocator, BitbucketUser, GetPullRequestInput,
    ListPullRequestsInput, RawBitbucketBranchingModel, auth_from_credential,
    bitbucket_query_string, bitbucket_state_filter, non_empty, normalize_change_request_id,
    normalize_repository_clone_urls, parse_bitbucket_remote_url, repository_owner_name,
    require_repository_locator, resolve_credential, select_clone_url, to_bitbucket_states,
};
use super::{
    BITBUCKET_API_REQUEST_TIMEOUT, BitbucketApiEnvConfig, BitbucketApiError, BitbucketApiOperation,
    CONCURRENCY, DEFAULT_MAX_RESPONSE_BYTES, MAX_REDIRECTS, RawBitbucketRepository, TOO_LARGE,
    bitbucket_serves_host,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_requests::{
    BitbucketPullRequest, BitbucketPullRequestList, NormalizedBitbucketPullRequestRecord,
    normalize_record,
};
use crate::forge::source_control_bitbucket::shared_definition::KIND;
use crate::forge::source_control_core::server_discovery::{
    SourceControlProviderAuth, SourceControlProviderAuthStatus,
};
use crate::forge::source_control_core::server_source_control_rate_limit::{
    RateLimitKey, RateLimitLease, SourceControlRateLimit, retry_at_from_header,
};
use crate::forge::source_control_core::shared_definition::http_url::{
    SourceControlHost as SourceControlDefinitionHost, recognize_remote_with,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, HttpResponse, read_limited_text,
};
use crate::server_source_control_host::SourceControlHost;
use crate::server_source_control_provider::{
    SourceControlProviderContext, SourceControlProviderInfo, source_branch,
};
use crate::settings_secret_value::{SettingsSecretValue, is_secret_reference};

pub(super) fn origin_of(value: &str) -> Option<String> {
    Some(Url::parse(value).ok()?.origin().ascii_serialization())
}

/// `encodeURIComponent`.
pub(super) fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Standard base64, for `HttpClientRequest.basicAuth`.
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or_default());
        let group = byte(0) << 16 | byte(1) << 8 | byte(2);
        for index in 0..4 {
            if index > chunk.len() {
                encoded.push('=');
            } else {
                let sextet = (group >> (18 - 6 * index)) & 63;
                encoded.push(char::from(ALPHABET[sextet as usize]));
            }
        }
    }
    encoded
}

/// `collectUint8StreamText`: the text and whether it was cut short. Keeps draining after that.
async fn collect_uint8_stream_text(
    mut stream: BoxStream<'static, Result<Vec<u8>, String>>,
    max_bytes: usize,
) -> Result<(String, bool), String> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if truncated {
            continue;
        }
        let remaining = max_bytes - bytes.len();
        truncated = chunk.len() > remaining || (remaining == 0 && !chunk.is_empty());
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
}

fn error_cause(message: impl std::fmt::Display) -> Value {
    json!({ "message": message.to_string() })
}

/// `readSourceControlHostSettings(settings, saved)`: settings that do not decode read as unset.
fn read_source_control_host_settings(saved: Option<&Value>) -> BitbucketCredentialSettings {
    let unset = || BitbucketCredentialSettings {
        access_token: SettingsSecretValue::Literal(String::new()),
        email: String::new(),
        api_token: SettingsSecretValue::Literal(String::new()),
    };
    let secret = |value: Option<&Value>| match value {
        None => Some(SettingsSecretValue::Literal(String::new())),
        Some(Value::String(literal)) => {
            Some(SettingsSecretValue::Literal(js_trim(literal).to_string()))
        }
        Some(value) => is_secret_reference(value).map(SettingsSecretValue::Reference),
    };
    let Some(saved) = saved.filter(|saved| !saved.is_null()) else {
        return unset();
    };
    let decode = || {
        let saved = saved.as_object()?;
        Some(BitbucketCredentialSettings {
            access_token: secret(saved.get("accessToken"))?,
            email: match saved.get("email") {
                None => String::new(),
                Some(email) => js_trim(email.as_str()?).to_string(),
            },
            api_token: secret(saved.get("apiToken"))?,
        })
    };
    decode().unwrap_or_else(unset)
}

/// The references a request reads: `SourceControlRateLimit.CredentialScope` and
/// `SourceControlRateLimit.Interactive`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BitbucketRequestContext {
    pub credential_scope: String,
    pub interactive: bool,
}

/// `resolveRepository`'s input.
#[derive(Debug, Clone, Default)]
pub(super) struct ResolveRepositoryInput<'a> {
    pub(super) cwd: &'a str,
    pub(super) reference: Option<&'a str>,
    pub(super) context: Option<&'a SourceControlProviderContext>,
    pub(super) repository: Option<&'a str>,
}

/// `resolveCheckoutRemote`'s input.
pub(super) struct ResolveCheckoutRemoteInput<'a> {
    pub(super) cwd: &'a str,
    pub(super) context: Option<&'a SourceControlProviderContext>,
    pub(super) destination_repository: &'a BitbucketRepositoryLocator,
    pub(super) source_repository_name: &'a str,
    pub(super) is_cross_repository: bool,
}

/// What `make` takes from its environment.
pub struct BitbucketApiOptions {
    /// The server's environment, for `BitbucketApiEnvConfig` and `BitbucketServesHost`.
    pub environment: HashMap<String, String>,
    pub host: Arc<dyn SourceControlHost>,
    /// `definition` of `shared/definition.ts`: the registry's `bitbucket` entry.
    pub definition: Arc<dyn SourceControlDefinitionHost>,
    /// Must not follow redirects itself: `follow` keeps them on the configured Bitbucket.
    pub http_client: HttpClient,
    pub limits: Arc<SourceControlRateLimit>,
    /// `Clock.currentTimeMillis`.
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// `BitbucketApi`.
pub struct BitbucketApi {
    config: BitbucketApiEnvConfig,
    environment: HashMap<String, String>,
    pub(super) host: Arc<dyn SourceControlHost>,
    definition: Arc<dyn SourceControlDefinitionHost>,
    http_client: HttpClient,
    limits: Arc<SourceControlRateLimit>,
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    slots: Semaphore,
    api_origin: Option<String>,
}

impl BitbucketApi {
    pub fn make(options: BitbucketApiOptions) -> Self {
        let config = BitbucketApiEnvConfig::read(&options.environment);
        Self {
            api_origin: origin_of(&config.base_url),
            config,
            environment: options.environment,
            host: options.host,
            definition: options.definition,
            http_client: options.http_client,
            limits: options.limits,
            now_ms: options.now_ms,
            slots: Semaphore::new(CONCURRENCY),
        }
    }

    async fn response_error(
        &self,
        operation: BitbucketApiOperation,
        response: HttpResponse,
    ) -> BitbucketApiError {
        let retry_at = response.headers.get("retry-after").map(String::as_str);
        let retry_at = retry_at_from_header(retry_at, (self.now_ms)()).map(|at| at as f64);
        let status = i64::from(response.status);
        match collect_uint8_stream_text(response.body, DEFAULT_MAX_RESPONSE_BYTES).await {
            Ok((text, _)) => BitbucketApiError::BitbucketResponseError {
                operation,
                status,
                response_body_length: text.encode_utf16().count() as u64,
                retry_at,
                user_facing_detail: None,
            },
            Err(cause) => BitbucketApiError::BitbucketResponseBodyReadError {
                operation,
                status,
                retry_at,
                cause: error_cause(cause),
            },
        }
    }

    fn serves_provider(&self, provider: Option<&SourceControlProviderInfo>) -> bool {
        let Some(provider) = provider.filter(|provider| provider.kind == KIND) else {
            return false;
        };
        let url = Url::parse(&provider.base_url).ok();
        let hostname = url.as_ref().and_then(Url::host_str).unwrap_or_default();
        bitbucket_serves_host(&self.environment, hostname)
    }

    pub(super) fn api_url(&self, path: &str) -> String {
        format!("{}{path}", self.config.base_url.trim_end_matches('/'))
    }

    pub(super) fn repository_url(
        &self,
        repository: &BitbucketRepositoryLocator,
        path: &str,
    ) -> String {
        self.api_url(&format!(
            "/repositories/{}/{}{path}",
            encode_uri_component(&repository.workspace),
            encode_uri_component(&repository.repo_slug)
        ))
    }

    async fn current_credential(&self) -> Result<Option<BitbucketCredential>, BitbucketApiError> {
        let settings = match self.host.get_with_secrets(KIND.to_string()).await {
            Ok(settings) => settings,
            Err(error) => {
                // No cause: a settings decode error can quote a hand-edited token.
                let operation = error.get("operation").and_then(Value::as_str);
                tracing::warn!(
                    operation,
                    "failed to read Bitbucket credentials from settings"
                );
                Value::Null
            }
        };
        let saved = settings
            .get("sourceControlHosts")
            .and_then(|hosts| hosts.get(KIND));
        resolve_credential(
            &read_source_control_host_settings(saved),
            settings.get("secretProviders").unwrap_or(&Value::Null),
            &self.config,
        )
    }

    async fn with_auth(&self, mut request: HttpRequest) -> Result<HttpRequest, BitbucketApiError> {
        let authorization = match self.current_credential().await? {
            None => return Ok(request),
            Some(BitbucketCredential::AccessToken { access_token }) => {
                format!("Bearer {access_token}")
            }
            Some(BitbucketCredential::ApiToken { email, api_token }) => {
                let credentials = base64_encode(format!("{email}:{api_token}").as_bytes());
                format!("Basic {credentials}")
            }
        };
        request
            .headers
            .push(("authorization".to_string(), authorization));
        Ok(request)
    }

    /// Every request waits for one of the shared slots, then honors the pause a 429 starts for the
    /// whole host. Each queued lookup would otherwise spend its own 429 and keep the quota
    /// exhausted. Background reads fail at once while paused; a write or an interactive read has a
    /// user waiting on it, so it still goes out.
    async fn throttled<T>(
        &self,
        context: &BitbucketRequestContext,
        method: &Method,
        effect: impl Future<Output = Result<T, BitbucketApiError>>,
    ) -> Result<T, BitbucketApiError> {
        // Never closed, so waiting for a slot cannot fail.
        let _slot = self.slots.acquire().await.ok();
        // The repository host PullRequestService keys its own backoff under, so both share one
        // pause.
        let key = RateLimitKey {
            provider: KIND.to_string(),
            host: "bitbucket.org".to_string(),
        };
        let scope = context.credential_scope.as_str();
        let lease = self
            .limits
            .check(&key, context.interactive || *method != Method::GET, scope)
            .map_err(BitbucketApiError::SourceControlRateLimitPausedError)?;
        let lease = RateLimitLease {
            provider: key.provider,
            host: key.host,
            lease,
        };
        let result = effect.await;
        match &result {
            Ok(_) => self.limits.record_success(&lease, scope),
            Err(
                BitbucketApiError::BitbucketResponseError {
                    status: 429,
                    retry_at,
                    ..
                }
                | BitbucketApiError::BitbucketResponseBodyReadError {
                    status: 429,
                    retry_at,
                    ..
                },
            ) => self
                .limits
                .record_rate_limit(&lease, retry_at.map(|at| at as i64), scope),
            Err(_) => {}
        }
        result
    }

    async fn decode_response<T: DeserializeOwned>(
        &self,
        operation: BitbucketApiOperation,
        response: HttpResponse,
    ) -> Result<T, BitbucketApiError> {
        if !(200..300).contains(&response.status) {
            return Err(self.response_error(operation, response).await);
        }
        let status = i64::from(response.status);
        let failed = |cause: Value| BitbucketApiError::BitbucketResponseDecodeError {
            operation,
            status,
            cause,
        };
        let read = read_limited_text(response.body).await;
        let (text, truncated) = read.map_err(|cause| failed(error_cause(cause)))?;
        if truncated {
            return Err(failed(error_cause(TOO_LARGE)));
        }
        serde_json::from_str(&text).map_err(|cause| failed(error_cause(cause)))
    }

    async fn within_timeout<T>(
        operation: BitbucketApiOperation,
        effect: impl Future<Output = Result<T, BitbucketApiError>>,
    ) -> Result<T, BitbucketApiError> {
        match tokio::time::timeout(BITBUCKET_API_REQUEST_TIMEOUT, effect).await {
            Ok(result) => result,
            Err(_) => Err(BitbucketApiError::BitbucketRequestError {
                operation,
                cause: json!({ "_tag": "TimeoutError" }),
            }),
        }
    }

    async fn execute(
        &self,
        operation: BitbucketApiOperation,
        request: HttpRequest,
    ) -> Result<HttpResponse, BitbucketApiError> {
        let request = self.with_auth(request).await?;
        (self.http_client)(request).await.map_err(|cause| {
            BitbucketApiError::BitbucketRequestError {
                operation,
                cause: error_cause(cause),
            }
        })
    }

    /// `body` is sent as JSON.
    pub(super) async fn execute_json<T: DeserializeOwned>(
        &self,
        context: &BitbucketRequestContext,
        operation: BitbucketApiOperation,
        method: Method,
        url: String,
        body: Option<&Value>,
    ) -> Result<T, BitbucketApiError> {
        let mut headers = vec![("accept".to_string(), "application/json".to_string())];
        if body.is_some() {
            headers.push(("content-type".to_string(), "application/json".to_string()));
        }
        let request = HttpRequest {
            method: method.clone(),
            url,
            headers,
            body: body.map(|body| body.to_string().into_bytes()),
        };
        let effect = Self::within_timeout(operation, async {
            let response = self.follow(operation, request).await?;
            self.decode_response(operation, response).await
        });
        self.throttled(context, &method, effect).await
    }

    pub(super) async fn resolve_repository(
        &self,
        input: ResolveRepositoryInput<'_>,
    ) -> Result<BitbucketRepositoryLocator, BitbucketApiError> {
        let not_found = || BitbucketApiError::BitbucketRepositoryRemoteNotFoundError {
            cwd: input.cwd.to_string(),
        };
        let context = input
            .context
            .filter(|context| context.provider.kind == KIND);
        if context.is_some_and(|context| !self.serves_provider(Some(&context.provider))) {
            // Falling back to another remote could act on a different repository.
            return Err(not_found());
        }
        if let Some(repository) = input.repository {
            return require_repository_locator(repository);
        }
        let link = input
            .reference
            .and_then(|reference| Url::parse(reference).ok())
            .and_then(|url| self.definition.parse_change_request_url(&url));
        if let Some(link) = link {
            return require_repository_locator(&link.repository);
        }
        if let Some(from_context) =
            context.and_then(|context| parse_bitbucket_remote_url(&context.remote_url))
        {
            return Ok(from_context);
        }
        let list_remotes = self
            .host
            .remotes(input.cwd.to_string())
            .await
            .map_err(
                |cause| BitbucketApiError::BitbucketRepositoryVcsResolveError {
                    cwd: input.cwd.to_string(),
                    cause,
                },
            )?;
        let remotes = list_remotes.await.map_err(|cause| {
            BitbucketApiError::BitbucketRepositoryRemotesListError {
                cwd: input.cwd.to_string(),
                cause,
            }
        })?;
        remotes["remotes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|remote| remote["url"].as_str())
            .filter(|url| {
                let provider = recognize_remote_with(self.definition.as_ref(), url);
                self.serves_provider(provider.as_ref())
            })
            .find_map(parse_bitbucket_remote_url)
            .ok_or_else(not_found)
    }

    pub(super) async fn get_repository_from_locator(
        &self,
        context: &BitbucketRequestContext,
        repository: &BitbucketRepositoryLocator,
    ) -> Result<RawBitbucketRepository, BitbucketApiError> {
        self.execute_json(
            context,
            BitbucketApiOperation::GetRepository,
            Method::GET,
            self.repository_url(repository, ""),
            None,
        )
        .await
    }

    pub(super) async fn get_repository(
        &self,
        context: &BitbucketRequestContext,
        input: ResolveRepositoryInput<'_>,
    ) -> Result<RawBitbucketRepository, BitbucketApiError> {
        let repository = self.resolve_repository(input).await?;
        self.get_repository_from_locator(context, &repository).await
    }

    pub(super) async fn get_branching_model_from_locator(
        &self,
        context: &BitbucketRequestContext,
        repository: &BitbucketRepositoryLocator,
    ) -> Result<RawBitbucketBranchingModel, BitbucketApiError> {
        self.execute_json(
            context,
            BitbucketApiOperation::GetBranchingModel,
            Method::GET,
            self.repository_url(repository, "/branching-model"),
            None,
        )
        .await
    }

    pub(super) async fn get_raw_pull_request_from_repository(
        &self,
        context: &BitbucketRequestContext,
        repository: &BitbucketRepositoryLocator,
        reference: &str,
    ) -> Result<BitbucketPullRequest, BitbucketApiError> {
        let id = encode_uri_component(&normalize_change_request_id(reference));
        self.execute_json(
            context,
            BitbucketApiOperation::GetPullRequest,
            Method::GET,
            self.repository_url(repository, &format!("/pullrequests/{id}")),
            None,
        )
        .await
    }

    async fn get_raw_pull_request(
        &self,
        context: &BitbucketRequestContext,
        input: &GetPullRequestInput,
    ) -> Result<BitbucketPullRequest, BitbucketApiError> {
        let repository = self
            .resolve_repository(ResolveRepositoryInput {
                cwd: &input.cwd,
                reference: Some(&input.reference),
                context: input.context.as_ref(),
                repository: None,
            })
            .await?;
        self.get_raw_pull_request_from_repository(context, &repository, &input.reference)
            .await
    }

    async fn read_config_value_nullable(&self, cwd: &str, key: String) -> Option<String> {
        let value = self.host.read_config_value(cwd.to_string(), key).await;
        value.ok().flatten()
    }

    /// The remote that already holds the source repository.
    async fn matching_checkout_remote(
        &self,
        input: &ResolveCheckoutRemoteInput<'_>,
    ) -> Option<String> {
        let context = input
            .context
            .filter(|context| context.provider.kind == KIND);
        let remote_name = match context {
            Some(context) => Some(context.remote_name.clone()),
            None => {
                let name = self.host.resolve_primary_remote_name(input.cwd.to_string());
                name.await.ok()
            }
        }
        .filter(|name| !name.is_empty())?;
        let remote_url = match context {
            Some(context) => Some(context.remote_url.clone()),
            None => {
                self.read_config_value_nullable(input.cwd, format!("remote.{remote_name}.url"))
                    .await
            }
        }
        .filter(|url| !url.is_empty())?;
        if context.is_none()
            && recognize_remote_with(self.definition.as_ref(), &remote_url).is_none()
        {
            return None;
        }
        let repository = parse_bitbucket_remote_url(&remote_url)?;
        let name = format!("{}/{}", repository.workspace, repository.repo_slug);
        (name.to_lowercase() == input.source_repository_name.to_lowercase()).then_some(remote_name)
    }

    /// Fails with the host's git error when the remote cannot be added.
    pub(super) async fn resolve_checkout_remote(
        &self,
        context: &BitbucketRequestContext,
        input: ResolveCheckoutRemoteInput<'_>,
    ) -> Result<String, ResolveCheckoutRemoteError> {
        if !input.is_cross_repository
            && let Some(remote_name) = self.matching_checkout_remote(&input).await
        {
            return Ok(remote_name);
        }
        let repository = self
            .get_repository(
                context,
                ResolveRepositoryInput {
                    cwd: input.cwd,
                    reference: None,
                    context: input.context,
                    repository: Some(input.source_repository_name),
                },
            )
            .await
            .map_err(ResolveCheckoutRemoteError::Bitbucket)?;
        let clone_urls = normalize_repository_clone_urls(&repository);
        // Git fetches from a remote's first URL; `config --get` returns the last of several, and
        // `git remote -v` applies `insteadOf` rewrites.
        let origin_remote_url = self
            .host
            .execute(
                "BitbucketApi.readOriginRemoteUrl".to_string(),
                input.cwd.to_string(),
                ["config", "--get-all", "remote.origin.url"]
                    .map(str::to_string)
                    .to_vec(),
                None,
                None,
            )
            .await
            .ok()
            .and_then(|result| non_empty(result.stdout.split('\n').next()));
        let preferred_name = if input.is_cross_repository {
            repository_owner_name(input.source_repository_name)
        } else {
            input.destination_repository.workspace.clone()
        };
        self.host
            .ensure_remote(
                input.cwd.to_string(),
                preferred_name,
                select_clone_url(&clone_urls, origin_remote_url.as_deref()),
            )
            .await
            .map_err(ResolveCheckoutRemoteError::Git)
    }

    fn trusted_url(&self, value: &str) -> Option<String> {
        if !value.starts_with("http://") && !value.starts_with("https://") {
            return Some(self.api_url(value));
        }
        let origin = origin_of(value)?;
        (Some(origin) == self.api_origin).then(|| value.to_string())
    }

    /// `trusted_url`, or the refusal to send the credential there.
    fn trusted(&self, target: &str) -> Result<String, BitbucketApiError> {
        self.trusted_url(target)
            .ok_or_else(|| BitbucketApiError::BitbucketUntrustedUrlError {
                host: origin_of(target).unwrap_or_else(|| "an unreadable url".to_string()),
            })
    }

    /// Redirects forward auth headers; restrict them to the configured Bitbucket.
    async fn follow(
        &self,
        operation: BitbucketApiOperation,
        mut request: HttpRequest,
    ) -> Result<HttpResponse, BitbucketApiError> {
        for _ in 0..MAX_REDIRECTS {
            let response = self.execute(operation, request.clone()).await?;
            let location = response.headers.get("location");
            let Some(location) = location.filter(|_| (300..400).contains(&response.status)) else {
                return Ok(response);
            };
            let next = Url::parse(&request.url)
                .and_then(|url| url.join(location))
                .map_err(|cause| BitbucketApiError::BitbucketRequestError {
                    operation,
                    cause: error_cause(cause),
                })?;
            request.url = self.trusted(next.as_str())?;
        }
        self.execute(operation, request).await
    }

    async fn send(
        &self,
        method: &Method,
        input: &BitbucketApiRequestInput,
    ) -> Result<HttpResponse, BitbucketApiError> {
        // Diff endpoints return patches, not JSON.
        let headers = match input.body {
            None => Vec::new(),
            Some(_) => vec![("content-type".to_string(), "application/json".to_string())],
        };
        let request = HttpRequest {
            method: method.clone(),
            url: self.trusted(&input.url)?,
            headers,
            body: input.body.clone().map(String::into_bytes),
        };
        self.follow(BitbucketApiOperation::Request, request).await
    }

    pub async fn request(
        &self,
        context: &BitbucketRequestContext,
        input: BitbucketApiRequestInput,
    ) -> Result<BitbucketApiRequestOutput, BitbucketApiError> {
        let operation = BitbucketApiOperation::Request;
        let method = match input.method {
            BitbucketApiMethod::Get => Method::GET,
            BitbucketApiMethod::Post => Method::POST,
            BitbucketApiMethod::Put => Method::PUT,
            BitbucketApiMethod::Delete => Method::DELETE,
        };
        // The timeout also caps redirect hops: no request can finish headers then stall its body
        // forever.
        let effect = Self::within_timeout(operation, async {
            let response = self.send(&method, &input).await?;
            if !(200..300).contains(&response.status) {
                return Err(self.response_error(operation, response).await);
            }
            let status = i64::from(response.status);
            let max_bytes = input.max_bytes.unwrap_or(DEFAULT_MAX_RESPONSE_BYTES);
            // `fetch` gives these statuses no body at all, which Node's stream reports as a failure.
            let collected = if matches!(response.status, 204 | 205) {
                Err("can not create stream from empty body".to_string())
            } else {
                collect_uint8_stream_text(response.body, max_bytes).await
            };
            let (body, truncated) =
                collected.map_err(|cause| BitbucketApiError::BitbucketResponseBodyReadError {
                    operation,
                    status,
                    retry_at: None,
                    cause: error_cause(cause),
                })?;
            Ok(BitbucketApiRequestOutput { body, truncated })
        });
        self.throttled(context, &method, effect).await
    }

    pub async fn probe_auth(&self, context: &BitbucketRequestContext) -> SourceControlProviderAuth {
        let auth = async {
            // Bitbucket answers anonymous /user with 401, so without a credential there is nothing
            // to ask.
            if self.current_credential().await?.is_none() {
                return Ok(auth_from_credential(None));
            }
            let user: Result<BitbucketUser, _> = self
                .execute_json(
                    context,
                    BitbucketApiOperation::ProbeAuth,
                    Method::GET,
                    self.api_url("/user"),
                    None,
                )
                .await;
            let Ok(user) = user else {
                let credential = self.current_credential().await?;
                return Ok(auth_from_credential(credential.as_ref()));
            };
            let account = user.username.or(user.display_name).or(user.account_id);
            Ok(SourceControlProviderAuth {
                status: SourceControlProviderAuthStatus::Authenticated,
                account: non_empty(account.as_deref()),
                host: Some("bitbucket.org".to_string()),
                detail: None,
                avatar_url: None,
                accounts: None,
            })
        };
        auth.await
            .unwrap_or_else(|error: BitbucketApiError| SourceControlProviderAuth {
                status: SourceControlProviderAuthStatus::Unauthenticated,
                account: None,
                host: Some("bitbucket.org".to_string()),
                detail: Some(error.message()),
                avatar_url: None,
                accounts: None,
            })
    }

    pub async fn list_pull_requests(
        &self,
        context: &BitbucketRequestContext,
        input: ListPullRequestsInput,
    ) -> Result<Vec<NormalizedBitbucketPullRequestRecord>, BitbucketApiError> {
        let repository = self
            .resolve_repository(ResolveRepositoryInput {
                cwd: &input.cwd,
                reference: None,
                context: input.context.as_ref(),
                repository: None,
            })
            .await?;
        let states = to_bitbucket_states(input.state);
        let branch = source_branch(&input.head_selector, input.source.as_ref());
        let query = bitbucket_query_string(&[
            format!("source.branch.name = \"{}\"", branch.replace('"', "\\\"")),
            bitbucket_state_filter(states),
        ]);
        let url = self.repository_url(&repository, "/pullrequests");
        let mut url =
            Url::parse(&url).map_err(|cause| BitbucketApiError::BitbucketRequestError {
                operation: BitbucketApiOperation::ListPullRequests,
                cause: error_cause(cause),
            })?;
        url.query_pairs_mut()
            .append_pair(
                "pagelen",
                &input.limit.unwrap_or(20).clamp(1, 50).to_string(),
            )
            .append_pair("sort", "-updated_on")
            .append_pair("q", &query)
            .extend_pairs(states.iter().map(|state| ("state", state)));
        let list: BitbucketPullRequestList = self
            .execute_json(
                context,
                BitbucketApiOperation::ListPullRequests,
                Method::GET,
                url.to_string(),
                None,
            )
            .await?;
        Ok(list.values.iter().map(normalize_record).collect())
    }

    pub async fn get_pull_request(
        &self,
        context: &BitbucketRequestContext,
        input: GetPullRequestInput,
    ) -> Result<NormalizedBitbucketPullRequestRecord, BitbucketApiError> {
        let pull_request = self.get_raw_pull_request(context, &input).await?;
        Ok(normalize_record(&pull_request))
    }
}

/// What `resolveCheckoutRemote` fails with; `checkoutPullRequest` wraps the git error.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ResolveCheckoutRemoteError {
    Bitbucket(BitbucketApiError),
    Git(Value),
}

/// The TS test's `makeLayer`, shared with the tests of `locator`.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "origin_of/test_layer.rs"]
pub mod test_layer;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "origin_of/tests.rs"]
mod tests;
