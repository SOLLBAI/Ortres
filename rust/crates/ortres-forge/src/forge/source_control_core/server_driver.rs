#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/source-control-core/src/server/driver.ts`.
//!
//! An instance holds its services as trait objects. The contract sign-in shapes are not typed here
//! yet, so those callbacks carry `serde_json::Value`.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::forge::source_control_core::server_discovery::SourceControlProviderDiscoverySpec;
use crate::forge::source_control_core::shared_definition::SourceControlDefinition;
use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
use crate::server_issue_tracker::IssueTrackerApi;
use crate::server_source_control_host::SourceControlHost;
use crate::server_source_control_provider::SourceControlProvider;

type BoxFuture<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'static>>;

/// A sign-in step; it fails with the encoded `SourceControlSignInError` (or a defect's value).
pub type SignInFuture<T> = Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'static>>;

/// What `SourceControlDriver::make` answers; it cannot fail.
pub type MakeInstance = Pin<Box<dyn Future<Output = SourceControlDriverInstance> + Send + 'static>>;

/// `SourceControlMediaRequest`: media the definition's `mediaUrl` claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceControlMediaRequest {
    /// A `fetchUrl` this host's definition returned from `mediaUrl`.
    pub url: String,
    /// Request headers to forward, such as `range`.
    pub headers: std::collections::BTreeMap<String, String>,
    /// `owner/name` of the change request the media is in, else of the checkout it was shown in.
    pub repository: Option<String>,
}

/// `SourceControlSignIn`: the server side of a definition's `credentials.appSignIn`.
///
/// Each TS method returns an Effect; in Rust each is a boxed future callback. `repositories` is
/// optional like the TS property.
#[derive(Clone)]
pub struct SourceControlSignIn {
    /// Replaces any sign-in already pending for `host`; resolves with the prompt.
    pub start: Arc<dyn Fn(String) -> SignInFuture<Value> + Send + Sync>,
    /// The outcome of the latest sign-in for `host`, waiting for it if pending.
    pub wait: Arc<dyn Fn(String) -> SignInFuture<Value> + Send + Sync>,
    /// Ends the sign-in pending for `host`; its `wait` fails as cancelled.
    pub cancel: Arc<dyn Fn(String) -> SignInFuture<()> + Send + Sync>,
    /// Drops the saved sign-in session for `host`.
    pub sign_out: Arc<dyn Fn(String) -> SignInFuture<()> + Send + Sync>,
    /// Whether the sign-in reaches `owner/name`, as `SourceControlAppAccess["status"]`.
    pub access: Arc<dyn Fn(String, String) -> SignInFuture<Value> + Send + Sync>,
    /// Repositories the sign-in's app installation can reach.
    pub repositories: Option<Arc<dyn Fn(String) -> SignInFuture<Value> + Send + Sync>>,
}

/// `SourceControlDriverInstance`: everything a running source-control driver exposes.
#[derive(Clone)]
pub struct SourceControlDriverInstance {
    pub source_control: Arc<dyn SourceControlProvider>,
    pub discovery: SourceControlProviderDiscoverySpec,
    /// Null for a host whose pull requests this build cannot read.
    pub pull_requests: Option<DriverPullRequests>,
    /// Absent for a host whose issues this build cannot read.
    pub issues: Option<Arc<dyn IssueTrackerApi>>,
    /// Fetches media the definition's `mediaUrl` claimed; `None` when the fetch went nowhere a
    /// response could come from.
    pub fetch_media: Option<
        Arc<dyn Fn(SourceControlMediaRequest) -> BoxFuture<Option<HttpResponse>> + Send + Sync>,
    >,
    pub sign_in: Option<SourceControlSignIn>,
    /// Whether the server's account on `host` starred `repository` (`owner/name`).
    pub is_repository_starred: Option<Arc<dyn Fn(String, String) -> BoxFuture<bool> + Send + Sync>>,
    /// Stars `repository` as the server's account on `host`; false when the forge refused.
    pub star_repository: Option<Arc<dyn Fn(String, String) -> BoxFuture<bool> + Send + Sync>>,
}

/// A host's `PullRequestProviderApi`. The ported hosts answer with inherent async methods and share
/// no trait (`PullRequestProviderApi` is synchronous), so a reader downcasts to the host's type.
pub type DriverPullRequests = Arc<dyn Any + Send + Sync>;

/// `SourceControlDriverServices`: what the server gives every driver. A driver builds anything else
/// it needs itself.
#[derive(Clone)]
pub struct SourceControlDriverServices {
    pub host: Arc<dyn SourceControlHost>,
}

/// `SourceControlDriver`: a kind, its definition, and how to build its server instance once.
#[derive(Clone)]
pub struct SourceControlDriver {
    pub kind: String,
    pub definition: SourceControlDefinition,
    /// Run once per server; state a host shares lives in what this builds.
    pub make: Arc<dyn Fn(SourceControlDriverServices) -> MakeInstance + Send + Sync>,
}

/// `defineSourceControlDriver`: identity helper that types a driver literal.
pub fn define_source_control_driver(driver: SourceControlDriver) -> SourceControlDriver {
    driver
}

/// `withOwnServices`: build a host's own `services`, then run `make` with the built context so the
/// services live as long as the instance that holds them.
pub async fn with_own_services<A, C, Make, MakeFut, Services, ServicesFut>(
    make: Make,
    services: Services,
) -> A
where
    Services: FnOnce() -> ServicesFut,
    ServicesFut: Future<Output = C>,
    Make: FnOnce(C) -> MakeFut,
    MakeFut: Future<Output = A>,
{
    let context = services().await;
    make(context).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    use crate::forge::source_control_core::server_discovery::SourceControlApiDiscoverySpec;
    use crate::server_source_control_provider::{
        ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
        GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
        ListChangeRequestsInput, SourceControlProviderError, SourceControlRepositoryCloneUrls,
    };

    struct Provider;

    type Answer<T> = futures::future::BoxFuture<'static, Result<T, SourceControlProviderError>>;

    impl SourceControlProvider for Provider {
        fn kind(&self) -> &str {
            "github"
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

    fn driver_instance() -> SourceControlDriverInstance {
        SourceControlDriverInstance {
            source_control: Arc::new(Provider),
            discovery: SourceControlProviderDiscoverySpec::Api(SourceControlApiDiscoverySpec {
                kind: "github".to_string(),
                label: "GitHub".to_string(),
                install_hint: String::new(),
                probe_auth: Arc::new(|| Box::pin(std::future::pending())),
            }),
            pull_requests: None,
            issues: None,
            fetch_media: None,
            sign_in: None,
            is_repository_starred: None,
            star_repository: None,
        }
    }

    fn definition() -> SourceControlDefinition {
        serde_json::from_value(json!({
            "kind": "github",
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
        .unwrap()
    }

    #[test]
    fn media_request_keeps_url_headers_and_optional_repository() {
        let mut headers = BTreeMap::new();
        headers.insert("range".to_string(), "bytes=0-10".to_string());
        let request = SourceControlMediaRequest {
            url: "https://example.com/media".to_string(),
            headers,
            repository: Some("owner/name".to_string()),
        };
        assert_eq!(request.url, "https://example.com/media");
        assert_eq!(request.headers["range"], "bytes=0-10");
        assert_eq!(request.repository.as_deref(), Some("owner/name"));
        let without_repository = SourceControlMediaRequest {
            repository: None,
            ..request
        };
        assert!(without_repository.repository.is_none());
    }

    #[test]
    fn define_source_control_driver_returns_the_same_driver() {
        let driver = SourceControlDriver {
            kind: "github".to_string(),
            definition: definition(),
            make: Arc::new(|_| Box::pin(async { driver_instance() })),
        };
        let defined = define_source_control_driver(driver.clone());
        assert_eq!(defined.kind, "github");
        assert_eq!(defined.definition, definition());
    }

    #[tokio::test]
    async fn sign_in_callbacks_carry_host_and_repository() {
        let sign_in = SourceControlSignIn {
            start: Arc::new(|host| {
                Box::pin(async move { Ok(json!({"host": host, "prompt": "device"})) })
            }),
            wait: Arc::new(|host| Box::pin(async move { Ok(json!({"host": host, "ok": true})) })),
            cancel: Arc::new(|host| {
                Box::pin(async move {
                    let _ = host;
                    Ok(())
                })
            }),
            sign_out: Arc::new(|host| {
                Box::pin(async move {
                    let _ = host;
                    Ok(())
                })
            }),
            access: Arc::new(|host, repository| {
                Box::pin(async move {
                    Ok(json!({"host": host, "repository": repository, "status": "granted"}))
                })
            }),
            repositories: Some(Arc::new(|host| {
                Box::pin(async move { Ok(json!({"host": host, "repositories": []})) })
            })),
        };
        assert_eq!(
            (sign_in.start)("github.com".to_string()).await.unwrap()["prompt"],
            "device"
        );
        assert_eq!(
            (sign_in.wait)("github.com".to_string()).await.unwrap()["ok"],
            true
        );
        (sign_in.cancel)("github.com".to_string()).await.unwrap();
        (sign_in.sign_out)("github.com".to_string()).await.unwrap();
        assert_eq!(
            (sign_in.access)("github.com".to_string(), "owner/name".to_string())
                .await
                .unwrap()["status"],
            "granted"
        );
        assert_eq!(
            (sign_in.repositories.as_ref().unwrap())("github.com".to_string())
                .await
                .unwrap()["repositories"],
            json!([])
        );
    }

    #[tokio::test]
    async fn driver_instance_keeps_optional_capabilities_absent_or_present() {
        let instance = driver_instance();
        assert!(instance.pull_requests.is_none());
        assert!(instance.issues.is_none());
        assert!(instance.fetch_media.is_none());
        assert!(instance.sign_in.is_none());
        assert!(instance.is_repository_starred.is_none());
        assert!(instance.star_repository.is_none());

        let with_capabilities = SourceControlDriverInstance {
            pull_requests: Some(Arc::new(Provider)),
            is_repository_starred: Some(Arc::new(|host, repository| {
                Box::pin(async move { Ok(host == "github.com" && repository == "owner/name") })
            })),
            star_repository: Some(Arc::new(|_, _| Box::pin(async { Ok(false) }))),
            ..instance
        };
        assert!(
            with_capabilities
                .pull_requests
                .as_ref()
                .is_some_and(|api| api.is::<Provider>())
        );
        let starred = (with_capabilities.is_repository_starred.as_ref().unwrap())(
            "github.com".to_string(),
            "owner/name".to_string(),
        )
        .await
        .unwrap();
        assert!(starred);
    }

    #[tokio::test]
    async fn with_own_services_builds_services_before_make() {
        let built = with_own_services(
            |context: &'static str| async move { format!("made with {context}") },
            || async { "host-services" },
        )
        .await;
        assert_eq!(built, "made with host-services");
    }
}
