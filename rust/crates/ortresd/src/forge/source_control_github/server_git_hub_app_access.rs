//! Port of `packages/source-control-github/src/server/GitHubAppAccess.ts`.
//!
//! `layer` is `GitHubAppAccess::make`.
#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ortres_shared::js_text::{js_trim, locale_compare};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::OnceCell;

use super::server_git_hub_app_sign_in::{GitHubAppSignIn, present};
use super::server_git_hub_request_policy::{
    GitHubApiAuthenticationError, GitHubApiError, GitHubApiResponseError, GitHubHeldCredential,
    GitHubRequestContext, PinnedGitHubCredential,
};
use super::server_git_hub_rest::{GitHubRest, GitHubRestInput};

#[derive(Deserialize)]
struct InstallationAccount {
    login: String,
}

#[derive(Deserialize)]
struct Installation {
    id: f64,
    repository_selection: String,
    /// The key is required, its value may be null.
    #[serde(deserialize_with = "Option::deserialize")]
    account: Option<InstallationAccount>,
}

#[derive(Deserialize)]
struct Installations {
    installations: Vec<Installation>,
}

#[derive(Deserialize)]
struct InstallationRepository {
    full_name: String,
    #[serde(default, deserialize_with = "present")]
    private: Option<bool>,
}

#[derive(Deserialize)]
struct InstallationRepositories {
    repositories: Vec<InstallationRepository>,
}

#[derive(Deserialize)]
struct Viewer {
    login: String,
}

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 10;
/// Installing the app on another account should show up soon after the user comes back.
const COVERAGE_TTL: Duration = Duration::from_secs(2 * 60);
/// A failed read answers `covered`; keep that briefly so an outage is not re-asked per request.
const COVERAGE_FAILURE_TTL: Duration = Duration::from_secs(30);
const COVERAGE_CAPACITY: usize = 8;

/// Whether the app sign-in reaches a repository; `signed-out` when the server is not signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitHubAppReach {
    Covered,
    NotCovered,
    SignedOut,
}

impl GitHubAppReach {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Covered => "covered",
            Self::NotCovered => "not-covered",
            Self::SignedOut => "signed-out",
        }
    }
}

/// Accounts that installed the app for all repositories, and repositories listed one by one.
#[derive(Default)]
struct AppCoverage {
    accounts: HashSet<String>,
    repositories: HashSet<String>,
}

/// One repository the signed-in app installation can reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubAppRepository {
    pub name_with_owner: String,
    pub account: String,
    pub private: bool,
}

/// Callers may name a repository as a URL, `host/owner/name` or `owner/name.git`.
fn owner_and_name(repository: &str) -> String {
    let lowered = js_trim(repository).to_lowercase();
    let named = lowered
        .strip_suffix(".git")
        .or_else(|| lowered.strip_suffix(".git/"))
        .unwrap_or(&lowered);
    let segments: Vec<&str> = named
        .split(['/', ':'])
        .filter(|segment| !segment.is_empty())
        .collect();
    segments[segments.len().saturating_sub(2)..].join("/")
}

fn normalized(host: &str) -> String {
    js_trim(host).to_lowercase()
}

/// A failed `readAsApp`: the request, or `SchemaError` for an answer that did not decode.
enum ReadError {
    Api(GitHubApiError),
    Schema,
}

/// `null` coverage is `None`: not signed in. A failure keeps no reason, since none is reported.
type Coverage = Result<Option<AppCoverage>, ()>;
/// The outcome and when it goes stale.
type Entry = Arc<OnceCell<(Coverage, Instant)>>;

pub struct GitHubAppAccess {
    api: Arc<GitHubRest>,
    app_sign_in: Arc<GitHubAppSignIn>,
    /// Least recently used first, by host and the sign-in it was read under.
    coverage: Mutex<Vec<(String, u64, Entry)>>,
    now: Arc<dyn Fn() -> Instant + Send + Sync>,
}

impl GitHubAppAccess {
    /// `make`.
    pub fn make(api: Arc<GitHubRest>, app_sign_in: Arc<GitHubAppSignIn>) -> Self {
        Self::make_with_clock(api, app_sign_in, Arc::new(Instant::now))
    }

    /// `make` under another clock.
    pub fn make_with_clock(
        api: Arc<GitHubRest>,
        app_sign_in: Arc<GitHubAppSignIn>,
        now: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            api,
            app_sign_in,
            coverage: Mutex::default(),
            now,
        }
    }

    /// Reads `path` as the app sign-in, whatever credential outranks it elsewhere.
    async fn read_as_app<A: DeserializeOwned>(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        operation: &str,
        path: String,
    ) -> Result<Option<A>, ReadError> {
        let app = self
            .api
            .app_credential(host)
            .await
            .map_err(|error| ReadError::Api(error.into()))?;
        let Some(app) = app else {
            return Ok(None);
        };
        let context = GitHubRequestContext {
            pinned: Some(PinnedGitHubCredential {
                host: host.to_string(),
                token: app.token,
                credential_fingerprint: app.fingerprint,
                source: None,
            }),
            ..context.clone()
        };
        let input = GitHubRestInput {
            host: host.to_string(),
            operation: operation.to_string(),
            path,
            allow_reserve: Some(true),
            ..GitHubRestInput::default()
        };
        let response = self
            .api
            .rest(&context, input)
            .await
            .map_err(ReadError::Api)?;
        serde_json::from_str::<Value>(&response.body)
            .and_then(serde_json::from_value)
            .map(Some)
            .map_err(|_| ReadError::Schema)
    }

    async fn read_installations(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        page: usize,
    ) -> Result<Option<Vec<Installation>>, ReadError> {
        let path = format!("user/installations?per_page={PAGE_SIZE}&page={page}");
        let listed: Option<Installations> = self
            .read_as_app(context, host, "appInstallations", path)
            .await?;
        Ok(listed.map(|listed| listed.installations))
    }

    async fn read_installation_repositories(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        installation: f64,
        page: usize,
    ) -> Result<Option<Vec<InstallationRepository>>, ReadError> {
        let path = format!(
            "user/installations/{installation}/repositories?per_page={PAGE_SIZE}&page={page}"
        );
        let listed: Option<InstallationRepositories> = self
            .read_as_app(context, host, "appInstallationRepositories", path)
            .await?;
        Ok(listed.map(|listed| listed.repositories))
    }

    async fn coverage_of(
        &self,
        context: &GitHubRequestContext,
        host: &str,
    ) -> Result<Option<AppCoverage>, ReadError> {
        let mut installations = Vec::new();
        for page in 1..=MAX_PAGES {
            let Some(listed) = self.read_installations(context, host, page).await? else {
                return Ok(None);
            };
            let count = listed.len();
            installations.extend(listed);
            if count < PAGE_SIZE {
                break;
            }
        }
        let mut coverage = AppCoverage::default();
        for installation in installations {
            let Some(account) = installation.account else {
                continue;
            };
            let login = account.login.to_lowercase();
            if installation.repository_selection == "all" {
                coverage.accounts.insert(login);
                continue;
            }
            let mut page = 1;
            loop {
                // Past the cap the list is cut short; count the whole account as reached rather than nag.
                if page > MAX_PAGES {
                    coverage.accounts.insert(login);
                    break;
                }
                let Some(listed) = self
                    .read_installation_repositories(context, host, installation.id, page)
                    .await?
                else {
                    return Ok(None);
                };
                let count = listed.len();
                coverage.repositories.extend(
                    listed
                        .into_iter()
                        .map(|repository| repository.full_name.to_lowercase()),
                );
                if count < PAGE_SIZE {
                    break;
                }
                page += 1;
            }
        }
        Ok(Some(coverage))
    }

    fn entry(&self, host: &str, sign_in: u64) -> Entry {
        let now = (self.now)();
        let mut cache = self.coverage.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = cache
            .iter()
            .position(|(cached, _, _)| cached == host)
            .map(|index| cache.remove(index))
            .filter(|(_, read_under, _)| *read_under == sign_in)
            .map(|(_, _, entry)| entry)
            .filter(|entry| entry.get().is_none_or(|(_, stale_at)| now < *stale_at))
            .unwrap_or_default();
        cache.push((host.to_string(), sign_in, Arc::clone(&entry)));
        if cache.len() > COVERAGE_CAPACITY {
            cache.remove(0);
        }
        entry
    }

    /// `None` is `unknown`: GitHub could not list the installations just now.
    async fn coverage_for(
        &self,
        context: &GitHubRequestContext,
        raw_host: &str,
        raw_repository: &str,
    ) -> Option<GitHubAppReach> {
        let host = normalized(raw_host);
        if !self.app_sign_in.enabled() {
            return Some(GitHubAppReach::SignedOut);
        }
        // Node signs in and out on its own, so the saved sign-in is compared on every read.
        let sign_in = self.app_sign_in.saved_sign_in_fingerprint(&host).await;
        let entry = self.entry(&host, sign_in);
        let (known, _) = entry
            .get_or_init(|| async {
                let known = self.coverage_of(context, &host).await.map_err(|_| ());
                let time_to_live = if known.is_ok() {
                    COVERAGE_TTL
                } else {
                    COVERAGE_FAILURE_TTL
                };
                (known, (self.now)() + time_to_live)
            })
            .await;
        let Some(known) = known.as_ref().ok()? else {
            return Some(GitHubAppReach::SignedOut);
        };
        let repository = owner_and_name(raw_repository);
        let owner = repository.split('/').next().unwrap_or_default();
        Some(
            if known.accounts.contains(owner) || known.repositories.contains(&repository) {
                GitHubAppReach::Covered
            } else {
                GitHubAppReach::NotCovered
            },
        )
    }

    /// Whether an installation covers `owner/name`. A check that fails answers `covered`, so a
    /// GitHub hiccup does not nag the user.
    pub async fn reach(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        repository: &str,
    ) -> GitHubAppReach {
        self.coverage_for(context, host, repository)
            .await
            .unwrap_or(GitHubAppReach::Covered)
    }

    /// The login the app sign-in acts as.
    pub async fn viewer(
        &self,
        context: &GitHubRequestContext,
        raw_host: &str,
    ) -> Result<String, GitHubApiError> {
        let host = normalized(raw_host);
        // A new sign-in can reach different installations than the cached answer.
        self.coverage
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(cached, _, _)| *cached != host);
        let read = self
            .read_as_app::<Viewer>(context, &host, "appViewer", "user".to_string())
            .await;
        match read {
            Ok(Some(viewer)) => Ok(viewer.login),
            Ok(None) | Err(ReadError::Schema) => Err(GitHubApiError::Authentication(
                GitHubApiAuthenticationError {
                    host,
                    operation: "appViewer".to_string(),
                },
            )),
            Err(ReadError::Api(error)) => Err(error),
        }
    }

    async fn read_repositories(
        &self,
        context: &GitHubRequestContext,
        host: &str,
    ) -> Result<Vec<GitHubAppRepository>, ReadError> {
        let mut found: Vec<GitHubAppRepository> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for page in 1..=MAX_PAGES {
            let Some(installations) = self.read_installations(context, host, page).await? else {
                return Ok(Vec::new());
            };
            let count = installations.len();
            for installation in installations {
                let Some(account) = installation.account else {
                    continue;
                };
                for repository_page in 1..=MAX_PAGES {
                    let Some(repositories) = self
                        .read_installation_repositories(
                            context,
                            host,
                            installation.id,
                            repository_page,
                        )
                        .await?
                    else {
                        return Ok(Vec::new());
                    };
                    let repository_count = repositories.len();
                    for repository in repositories {
                        if seen.insert(repository.full_name.to_lowercase()) {
                            found.push(GitHubAppRepository {
                                name_with_owner: repository.full_name,
                                account: account.login.clone(),
                                private: repository.private.unwrap_or(false),
                            });
                        }
                    }
                    if repository_count < PAGE_SIZE {
                        break;
                    }
                }
            }
            if count < PAGE_SIZE {
                break;
            }
        }
        found.sort_by(|left, right| {
            locale_compare(&left.account, &right.account)
                .then_with(|| locale_compare(&left.name_with_owner, &right.name_with_owner))
        });
        Ok(found)
    }

    /// Every repository the app installations behind this sign-in can reach.
    pub async fn repositories(
        &self,
        context: &GitHubRequestContext,
        raw_host: &str,
    ) -> Result<Vec<GitHubAppRepository>, GitHubApiError> {
        let host = normalized(raw_host);
        self.read_repositories(context, &host)
            .await
            .map_err(|error| match error {
                ReadError::Api(error) => error,
                ReadError::Schema => GitHubApiError::Response(GitHubApiResponseError {
                    host,
                    operation: "appRepositories".to_string(),
                    status: 200,
                    github_errors: Some(vec![
                        "GitHub returned an unreadable repository list.".to_string(),
                    ]),
                    github_error_types: None,
                }),
            })
    }

    /// The credential for work pinned to one repository: the app's only where an installation is
    /// confirmed to cover it, the user's own otherwise when there is one.
    pub async fn credential_for(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        repository: &str,
    ) -> Result<GitHubHeldCredential, GitHubApiError> {
        // Pinned work cannot be handed on, so only confirmed app access keeps the app credential.
        let covered =
            self.coverage_for(context, host, repository).await == Some(GitHubAppReach::Covered);
        if !covered && let Ok(personal) = self.api.credential(context, host, true).await {
            return Ok(personal);
        }
        self.api.credential(context, host, false).await
    }
}

/// The TS cases run over the whole request stack in `server_git_hub_app_sign_in/request_tests.rs`.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::HashMap;

    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::forge::source_control_core::server_source_control_rate_limit;
    use crate::forge::source_control_github::server_git_hub_app_sign_in::Dependencies;
    use crate::forge::source_control_github::server_git_hub_credentials::{
        BoxFuture, GitHubCredentials, HostSettings,
    };
    use crate::forge::source_control_github::server_git_hub_quota;
    use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;

    struct Settings(bool);

    impl HostSettings for Settings {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            let session = json!({
                "accessToken": "ghu_current",
                "accessTokenExpiresAt": null,
                "refreshToken": null,
                "refreshTokenExpiresAt": null,
            });
            let sign_ins = if self.0 {
                json!({ "github.com": session.to_string() })
            } else {
                json!({})
            };
            Box::pin(async move {
                Ok(json!({ "sourceControlHosts": { "github": { "signIns": sign_ins } } }))
            })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
    }

    fn access(
        signed_in: bool,
        handle: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> GitHubAppAccess {
        access_over(Arc::new(Settings(signed_in)), handle)
    }

    /// Settings that Node writes: each read sees the latest.
    struct Written(Mutex<bool>);

    impl HostSettings for Written {
        fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
            let signed_in = *self.0.lock().unwrap();
            Box::pin(async move { Settings(signed_in).get().await })
        }
        fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
        fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
            self.get()
        }
    }

    #[tokio::test]
    async fn a_sign_in_and_a_sign_out_in_node_are_seen_on_the_next_request() {
        let settings = Arc::new(Written(Mutex::new(false)));
        let access = access_over(settings.clone(), |url| {
            if url.contains("/repositories") {
                json!({ "repositories": [] })
            } else {
                json!({ "installations": [{
                    "id": 1, "repository_selection": "all", "account": { "login": "Acme" },
                }] })
            }
        });
        let context = GitHubRequestContext::default();
        let mut seen = Vec::new();
        for signed_in in [false, true, false] {
            *settings.0.lock().unwrap() = signed_in;
            seen.push(access.reach(&context, "github.com", "acme/one").await);
        }
        assert_eq!(
            seen,
            [
                GitHubAppReach::SignedOut,
                GitHubAppReach::Covered,
                GitHubAppReach::SignedOut
            ]
        );
    }

    fn access_over(
        settings: Arc<dyn HostSettings>,
        handle: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> GitHubAppAccess {
        let sign_in = Arc::new(GitHubAppSignIn::make(Dependencies {
            settings: settings.clone(),
            http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
            client_id: Some("Iv-test-client".to_string()),
            now: Arc::new(|| 0.0),
            sleep: Arc::new(|_| Box::pin(async {})),
        }));
        let rest = GitHubRest::layer(
            Arc::new(move |request| {
                let body = handle(&request.url).to_string().into_bytes();
                Box::pin(async move {
                    Ok(HttpResponse {
                        status: 200,
                        headers: HashMap::new(),
                        body: futures::stream::iter([Ok(body)]).boxed(),
                    })
                })
            }),
            Arc::new(GitHubCredentials::make(
                settings,
                Arc::new(|_| Box::pin(async { Err(json!({})) })),
                HashMap::new(),
                "/".to_string(),
            )),
            sign_in.clone(),
            Arc::new(server_git_hub_quota::layer()),
            Arc::new(server_source_control_rate_limit::layer()),
        );
        GitHubAppAccess::make(Arc::new(rest), sign_in)
    }

    #[test]
    fn reads_owner_and_name_from_every_spelling() {
        for spelling in [
            " Acme/One ",
            "acme/one.git",
            "acme/one.git/",
            "github.com/acme/one",
            "https://github.com/acme/one",
            "git@github.com:acme/one.git",
        ] {
            assert_eq!(owner_and_name(spelling), "acme/one");
        }
        assert_eq!(owner_and_name("one"), "one");
        assert_eq!(owner_and_name(""), "");
    }

    #[tokio::test]
    async fn an_unreadable_answer_fails_the_listing_and_names_no_viewer() {
        let access = access(true, |_| json!({}));
        let context = GitHubRequestContext::default();
        let error = access
            .repositories(&context, " GitHub.com ")
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "GitHub returned an error: GitHub returned an unreadable repository list."
        );
        let error = access.viewer(&context, "github.com").await.unwrap_err();
        assert_eq!(
            error,
            GitHubApiError::Authentication(GitHubApiAuthenticationError {
                host: "github.com".to_string(),
                operation: "appViewer".to_string(),
            })
        );
    }

    #[tokio::test]
    async fn signed_out_lists_nothing_and_names_no_viewer() {
        let access = access(false, |_| json!({}));
        let context = GitHubRequestContext::default();
        assert_eq!(
            access.repositories(&context, "github.com").await,
            Ok(Vec::new())
        );
        let error = access.viewer(&context, "github.com").await.unwrap_err();
        assert_eq!(error.tag(), "GitHubApiAuthenticationError");
    }

    #[tokio::test]
    async fn counts_an_account_past_the_page_cap_as_reached_and_skips_one_without_an_account() {
        let access = access(true, |url| {
            if url.contains("/user/installations?") {
                return json!({ "installations": [
                    { "id": 1, "repository_selection": "all", "account": null },
                    { "id": 2, "repository_selection": "selected", "account": { "login": "Acme" } },
                ] });
            }
            let full = json!({ "full_name": "Acme/One" });
            json!({ "repositories": vec![full; PAGE_SIZE] })
        });
        let context = GitHubRequestContext::default();
        let reached = access.reach(&context, "github.com", "acme/unlisted").await;
        assert_eq!(reached, GitHubAppReach::Covered);
        let other = access.reach(&context, "github.com", "other/one").await;
        assert_eq!(other, GitHubAppReach::NotCovered);
        let listed = access.repositories(&context, "github.com").await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name_with_owner, "Acme/One");
        assert!(!listed[0].private);
    }
}
