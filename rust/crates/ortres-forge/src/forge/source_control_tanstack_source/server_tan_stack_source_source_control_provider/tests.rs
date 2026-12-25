#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::forge::source_control_tanstack_source::server_tan_stack_source_api::testing::credentials;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlProcessOutput,
};
use crate::server_source_control_provider::SourceControlRefSelector;

const REMOTE: &str = "https://source.tanstack.com/@acme/web.git";

/// Settings, one remote, and no process: `src` must not be spawned.
struct Host(Value);

macro_rules! unexpected {
    ($($name:ident($($argument:ty),*) -> $answer:ty;)*) => {$(
        fn $name(&self, $(_: $argument),*) -> BoxFuture<'_, Result<$answer, Value>> {
            panic!(concat!("unexpected ", stringify!($name)))
        }
    )*};
}

impl SourceControlHost for Host {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(std::future::ready(Ok(self.0.clone())))
    }

    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }

    fn resolve_primary_remote_name(&self, _cwd: String) -> BoxFuture<'_, Result<String, Value>> {
        Box::pin(std::future::ready(Ok("origin".to_owned())))
    }

    fn read_config_value(
        &self,
        _cwd: String,
        _key: String,
    ) -> BoxFuture<'_, Result<Option<String>, Value>> {
        Box::pin(std::future::ready(Ok(Some(REMOTE.to_owned()))))
    }

    unexpected! {
        update(Value) -> Value;
        run(SourceControlProcessInput) -> SourceControlProcessOutput;
        execute(String, String, Vec<String>, Option<usize>, Option<bool>)
            -> SourceControlGitOutput;
        resolve_commit(String, String) -> String;
        remotes(String) -> BoxFuture<'static, Result<Value, Value>>;
        ensure_remote(String, String, String) -> String;
        list_local_branch_names(String) -> Vec<String>;
        fetch_remote_branch(SourceControlGitRemoteBranch, String) -> ();
        fetch_remote_tracking_branch(SourceControlGitRemoteBranch) -> ();
        set_branch_upstream(SourceControlGitRemoteBranch, String) -> ();
        create_branch(String, String, String) -> ();
        write_config_value(String, String, String) -> ();
        switch_ref(Value) -> Value;
    }
}

type Seen = Arc<Mutex<Vec<(String, String, Option<Value>)>>>;

fn api(answer: fn(&str) -> Value) -> (Arc<TanStackSourceApi>, Seen) {
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let client: HttpClient = Arc::new(move |request| {
        let url = request.url.to_string();
        let path = url
            .split_once("/api/v1")
            .map_or_else(|| url.clone(), |(_, path)| path.to_owned());
        let body = (request.body.as_deref()).map(|body| serde_json::from_slice(body).unwrap());
        let text = answer(&path).to_string();
        recorded
            .lock()
            .unwrap()
            .push((request.method.to_string(), path, body));
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: Default::default(),
                body: stream::iter([Ok(text.into_bytes())]).boxed(),
            })
        })
    });
    (
        Arc::new(TanStackSourceApi::make(client, credentials())),
        seen,
    )
}

// TanStackSourceSourceControlProvider.test.ts:180
#[tokio::test]
async fn asks_source_for_the_companion_and_opens_the_pull_request_as_private() {
    let (api, seen) = api(|_| {
        json!({
            "owner": "acme",
            "name": "web.private",
            "defaultBranch": null,
            "cloneUrl": "https://source.tanstack.com/@acme/web.private.git",
        })
    });
    let provider = TanStackSourceSourceControlProvider::make(api, Arc::new(Host(json!({}))));
    let companion = provider
        .private_change_request_remote(PrivateChangeRequestRemoteInput {
            cwd: "/repo".to_owned(),
            context: None,
        })
        .await
        .unwrap();
    assert_eq!(
        (companion.url.as_str(), companion.repository.as_str()),
        (
            "https://source.tanstack.com/@acme/web.private.git",
            "acme/web.private"
        )
    );
    let folder = tempfile::tempdir().unwrap();
    let body_file = folder.path().join("body.md");
    std::fs::write(&body_file, "Body").unwrap();
    provider
        .create_change_request(CreateChangeRequestInput {
            cwd: "/repo".to_owned(),
            base_ref_name: "main".to_owned(),
            head_selector: "sec/fix".to_owned(),
            title: "Fix".to_owned(),
            body_file: body_file.to_string_lossy().into_owned(),
            private: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (
                "POST".to_owned(),
                "/repos/acme/web/private-remote".to_owned(),
                None
            ),
            (
                "POST".to_owned(),
                "/repos/acme/web/pulls".to_owned(),
                Some(json!({
                    "title": "Fix", "head": "sec/fix", "base": "main", "body": "Body",
                    "private": true,
                }))
            ),
        ]
    );
}

async fn probe(environment: &[(&str, &str)]) -> SourceControlProviderDiscoveryItem {
    let (api, _) = api(|_| json!({ "username": "token-user" }));
    let services = HostServices {
        platform: "linux".to_owned(),
        architecture: "x64".to_owned(),
        environment: (environment.iter())
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        resolve_executable: Arc::new(|_, _, _| None),
    };
    let spec = make_discovery(Arc::new(Host(json!({}))), api, Arc::new(services));
    let SourceControlProviderDiscoverySpec::ManagedCli(spec) = spec else {
        panic!("expected a managed CLI");
    };
    (spec.probe)("/repo".to_owned()).await
}

// TanStackSourceSourceControlProvider.test.ts:264
#[tokio::test]
async fn spawns_nothing_for_an_src_that_is_not_on_path() {
    let missing = probe(&[]).await;
    assert_eq!(missing.status, "missing");
    let signed_in = probe(&[("SRC_TOKEN", "token")]).await;
    assert_eq!(signed_in.status, "available");
    assert_eq!(
        signed_in.auth.status,
        SourceControlProviderAuthStatus::Authenticated
    );
    assert_eq!(signed_in.auth.account.as_deref(), Some("token-user"));
}

#[test]
fn picks_the_environment_account_then_the_chosen_then_the_active_one() {
    let account = |name: &str, active: bool, variable: Option<&str>| TanStackSourceAuthAccount {
        host: TANSTACK_SOURCE_HOST.to_owned(),
        account: name.to_owned(),
        authenticated: true,
        active,
        error: None,
        environment_variable: variable.map(str::to_owned),
    };
    let mut accounts = vec![account("a", false, None), account("b", true, None)];
    let name = |accounts: &[TanStackSourceAuthAccount], choice| {
        effective_account(accounts, choice).map(|entry| entry.account.clone())
    };
    assert_eq!(name(&accounts, Some("a")).as_deref(), Some("a"));
    assert_eq!(name(&accounts, Some("gone")).as_deref(), Some("b"));
    accounts.push(account("env", false, Some("SRC_TOKEN")));
    assert_eq!(name(&accounts, Some("a")).as_deref(), Some("env"));
}

#[tokio::test]
async fn refuses_a_head_from_another_repository() {
    let (api, seen) = api(|_| json!({}));
    let provider = TanStackSourceSourceControlProvider::make(api, Arc::new(Host(json!({}))));
    let refused = provider
        .create_change_request(CreateChangeRequestInput {
            cwd: "/repo".to_owned(),
            head_selector: "fix".to_owned(),
            source: Some(SourceControlRefSelector {
                ref_name: "fix".to_owned(),
                owner: Some("bob".to_owned()),
                repository: None,
            }),
            ..Default::default()
        })
        .await;
    assert!(refused.unwrap_err().detail.contains("same repository"));
    assert!(seen.lock().unwrap().is_empty());
}
