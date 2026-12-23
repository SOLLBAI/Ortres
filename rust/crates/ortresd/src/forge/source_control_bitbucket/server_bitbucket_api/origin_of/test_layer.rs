use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit::make_with_clock;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlGitRemoteBranch, SourceControlProcessInput,
    SourceControlProcessOutput,
};

pub(in super::super) struct Reply {
    pub(in super::super) status: u16,
    pub(in super::super) headers: Vec<(&'static str, String)>,
    pub(in super::super) body: String,
}

pub(in super::super) fn reply(status: u16, body: &str) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: body.to_string(),
    }
}

pub(in super::super) fn json_reply(body: Value) -> Reply {
    reply(200, &body.to_string())
}

pub(in super::super) type Respond = Arc<dyn Fn(&HttpRequest) -> Reply + Send + Sync>;

/// The host's settings and git. Every git call is recorded as `[name, ...arguments]`.
pub(in super::super) struct TestHost {
    pub(in super::super) settings: Mutex<Value>,
    pub(in super::super) remote_url: String,
    pub(in super::super) origin_urls: String,
    pub(in super::super) local_branches: Vec<String>,
    pub(in super::super) calls: Mutex<Vec<Value>>,
}

impl TestHost {
    fn answer<T: Send + 'static>(&self, call: Value, answer: T) -> BoxFuture<'static, T> {
        self.calls.lock().unwrap().push(call);
        Box::pin(std::future::ready(answer))
    }

    pub(in super::super) fn calls_of(&self, name: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|call| call[0] == name)
            .cloned()
            .collect()
    }

    /// `settings.update({ sourceControlHosts: { bitbucket } })`.
    pub(in super::super) fn save(&self, bitbucket: &Value) {
        let mut settings = self.settings.lock().unwrap();
        for (name, value) in bitbucket.as_object().unwrap() {
            settings["sourceControlHosts"][KIND][name] = value.clone();
        }
    }
}

impl SourceControlHost for TestHost {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(std::future::ready(Ok(self
            .settings
            .lock()
            .unwrap()
            .clone())))
    }

    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }

    fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        panic!("unexpected settings.update")
    }

    fn run(
        &self,
        _input: SourceControlProcessInput,
    ) -> BoxFuture<'_, Result<SourceControlProcessOutput, Value>> {
        panic!("unexpected process.run")
    }

    fn execute(
        &self,
        _operation: String,
        cwd: String,
        args: Vec<String>,
        _max_output_bytes: Option<usize>,
        _append_truncation_marker: Option<bool>,
    ) -> BoxFuture<'_, Result<SourceControlGitOutput, Value>> {
        let output = SourceControlGitOutput {
            exit_code: json!(0),
            stdout: self.origin_urls.clone(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        self.answer(json!(["execute", cwd, args]), Ok(output))
    }

    fn resolve_commit(
        &self,
        _cwd: String,
        _revision: String,
    ) -> BoxFuture<'_, Result<String, Value>> {
        panic!("unexpected git.resolveCommit")
    }

    fn remotes(
        &self,
        cwd: String,
    ) -> BoxFuture<'_, Result<BoxFuture<'static, Result<Value, Value>>, Value>> {
        let remotes = json!({
            "remotes": [{ "name": "origin", "url": self.remote_url, "isPrimary": true }],
        });
        let list: BoxFuture<'static, Result<Value, Value>> =
            Box::pin(std::future::ready(Ok(remotes)));
        self.answer(json!(["remotes", cwd]), Ok(list))
    }

    fn read_config_value(
        &self,
        cwd: String,
        key: String,
    ) -> BoxFuture<'_, Result<Option<String>, Value>> {
        let url = "git@bitbucket.org:pingdotgg/t3code.git".to_string();
        self.answer(json!(["readConfigValue", cwd, key]), Ok(Some(url)))
    }

    fn resolve_primary_remote_name(&self, cwd: String) -> BoxFuture<'_, Result<String, Value>> {
        self.answer(
            json!(["resolvePrimaryRemoteName", cwd]),
            Ok("origin".to_string()),
        )
    }

    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> BoxFuture<'_, Result<String, Value>> {
        self.answer(
            json!(["ensureRemote", cwd, preferred_name, url]),
            Ok("octocat".to_string()),
        )
    }

    fn list_local_branch_names(&self, cwd: String) -> BoxFuture<'_, Result<Vec<String>, Value>> {
        self.answer(
            json!(["listLocalBranchNames", cwd]),
            Ok(self.local_branches.clone()),
        )
    }

    fn fetch_remote_branch(
        &self,
        input: SourceControlGitRemoteBranch,
        local_branch: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        self.answer(json!(["fetchRemoteBranch", input, local_branch]), Ok(()))
    }

    fn fetch_remote_tracking_branch(
        &self,
        input: SourceControlGitRemoteBranch,
    ) -> BoxFuture<'_, Result<(), Value>> {
        self.answer(json!(["fetchRemoteTrackingBranch", input]), Ok(()))
    }

    fn set_branch_upstream(
        &self,
        input: SourceControlGitRemoteBranch,
        branch: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        self.answer(json!(["setBranchUpstream", input, branch]), Ok(()))
    }

    fn create_branch(
        &self,
        _cwd: String,
        _branch: String,
        _start_point: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        panic!("unexpected git.createBranch")
    }

    fn write_config_value(
        &self,
        _cwd: String,
        _key: String,
        _value: String,
    ) -> BoxFuture<'_, Result<(), Value>> {
        panic!("unexpected git.writeConfigValue")
    }

    fn switch_ref(&self, input: Value) -> BoxFuture<'_, Result<Value, Value>> {
        let answer = json!({ "refName": input["refName"] });
        self.answer(json!(["switchRef", input]), Ok(answer))
    }
}

pub(in super::super) struct Layer {
    pub(in super::super) api: Arc<BitbucketApi>,
    pub(in super::super) host: Arc<TestHost>,
    pub(in super::super) requests: Arc<Mutex<Vec<HttpRequest>>>,
    /// `TestClock`, in milliseconds.
    pub(in super::super) now: Arc<AtomicI64>,
}

impl Layer {
    pub(in super::super) fn urls(&self) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests.iter().map(|request| request.url.clone()).collect()
    }

    pub(in super::super) fn last_authorization(&self) -> Option<String> {
        let requests = self.requests.lock().unwrap();
        let headers = &requests.last()?.headers;
        let authorization = headers.iter().find(|(name, _)| name == "authorization");
        authorization.map(|(_, value)| value.clone())
    }
}

/// `makeLayer`'s optional input.
pub(in super::super) struct LayerInput {
    pub(in super::super) env: Vec<(&'static str, &'static str)>,
    pub(in super::super) remote_url: &'static str,
    pub(in super::super) origin_urls: &'static str,
    pub(in super::super) local_branches: Vec<String>,
    /// Holds the answer until it resolves, in place of answering at once.
    pub(in super::super) answer: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

impl Default for LayerInput {
    fn default() -> Self {
        Self {
            env: vec![
                (
                    "ORTRES_BITBUCKET_API_BASE_URL",
                    "https://api.test.local/2.0",
                ),
                ("ORTRES_BITBUCKET_EMAIL", "user@example.com"),
                ("ORTRES_BITBUCKET_API_TOKEN", "token"),
            ],
            remote_url: "git@bitbucket.org:pingdotgg/t3code.git",
            origin_urls: "git@bitbucket.org:pingdotgg/t3code.git\n",
            local_branches: Vec::new(),
            answer: Arc::new(|| Box::pin(async {})),
        }
    }
}

pub(in super::super) fn make_layer(
    input: LayerInput,
    respond: impl Fn(&HttpRequest) -> Reply + Send + Sync + 'static,
) -> Layer {
    let respond: Respond = Arc::new(respond);
    let host = Arc::new(TestHost {
        settings: Mutex::new(json!({ "sourceControlHosts": {}, "secretProviders": {} })),
        remote_url: input.remote_url.to_string(),
        origin_urls: input.origin_urls.to_string(),
        local_branches: input.local_branches,
        calls: Mutex::default(),
    });
    let requests: Arc<Mutex<Vec<HttpRequest>>> = Arc::default();
    let now = Arc::new(AtomicI64::new(0));
    let now_ms = {
        let now = Arc::clone(&now);
        move || now.load(Ordering::SeqCst)
    };
    let http_client: HttpClient = {
        let (requests, answer) = (Arc::clone(&requests), input.answer);
        Arc::new(move |request| {
            let reply = respond(&request);
            requests.lock().unwrap().push(request);
            let answer = answer();
            Box::pin(async move {
                answer.await;
                Ok(HttpResponse {
                    status: reply.status,
                    headers: reply
                        .headers
                        .into_iter()
                        .map(|(name, value)| (name.to_string(), value))
                        .collect(),
                    body: futures::stream::iter([Ok(reply.body.into_bytes())]).boxed(),
                })
            })
        })
    };
    let registry = built_in_source_control_definitions().unwrap();
    let definition = registry
        .definitions()
        .iter()
        .find(|host| host.definition().kind == KIND)
        .unwrap();
    let api = BitbucketApi::make(BitbucketApiOptions {
        environment: input
            .env
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        host: Arc::clone(&host) as Arc<dyn SourceControlHost>,
        definition: Arc::clone(definition),
        http_client,
        limits: Arc::new(make_with_clock(Box::new(now_ms.clone()))),
        now_ms: Arc::new(now_ms),
    });
    Layer {
        api: Arc::new(api),
        host,
        requests,
        now,
    }
}

pub(in super::super) fn bitbucket_pull_request() -> Value {
    json!({
        "id": 42,
        "title": "Add Bitbucket provider",
        "state": "OPEN",
        "updated_on": "2026-01-02T00:00:00.000Z",
        "links": {
            "html": { "href": "https://bitbucket.org/pingdotgg/t3code/pull-requests/42" },
        },
        "source": {
            "branch": { "name": "feature/source-control" },
            "repository": { "full_name": "octocat/t3code", "workspace": { "slug": "octocat" } },
        },
        "destination": {
            "branch": { "name": "main" },
            "repository": { "full_name": "pingdotgg/t3code", "workspace": { "slug": "pingdotgg" } },
        },
    })
}

pub(in super::super) fn repository_json() -> Value {
    json!({
        "full_name": "pingdotgg/t3code",
        "links": {
            "html": { "href": "https://bitbucket.org/pingdotgg/t3code" },
            "clone": [
                { "name": "https", "href": "https://bitbucket.org/pingdotgg/t3code.git" },
                { "name": "ssh", "href": "git@bitbucket.org:pingdotgg/t3code.git" },
            ],
        },
        "mainbranch": { "name": "main" },
    })
}

pub(in super::super) fn provider_context(
    base_url: &str,
    remote_name: &str,
    remote_url: &str,
) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: KIND.to_string(),
            name: "Bitbucket".to_string(),
            base_url: base_url.to_string(),
        },
        remote_name: remote_name.to_string(),
        remote_url: remote_url.to_string(),
        requested_host: None,
    }
}
