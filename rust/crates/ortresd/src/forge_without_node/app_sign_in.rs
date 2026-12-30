//! `OrtresdGitHubAppTokens.ts`: the one that refreshes and saves the sign-in of the GitHub app. A
//! refresh retires the old refresh token, so a second one would sign the user out.

use std::sync::{Arc, OnceLock};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::{feature_flags, host_process};
use serde_json::{Value, json};

use super::Answer;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, GitHubAppSignIn, over_http,
};
use crate::forge::source_control_github::server_git_hub_credentials::HostSettings;
use crate::git_without_node::ReadSettings;
use crate::orchestrator_runtime::run::made_services;
use crate::owned_tables::now_millis;

/// Takes a patch of the settings.
pub type UpdateSettings =
    Arc<dyn Fn(Value) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// All that is told of a failure: a cause can quote the request, which holds the refresh token.
const FAILED: &str = "Could not read the GitHub app sign-in";
const NOT_SAVED: &str = "Could not save the GitHub app sign-in";

pub(super) struct SettingsHere {
    pub read: ReadSettings,
    pub update: UpdateSettings,
}

fn failure(message: String) -> Value {
    json!({ "name": "Error", "message": message })
}

impl HostSettings for SettingsHere {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        async move {
            let settings = (self.read)().await;
            let settings =
                settings.ok_or_else(|| failure("The settings cannot be read.".to_owned()));
            settings.map(|settings| Value::clone(&settings))
        }
        .boxed()
    }

    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }

    fn update(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        async move {
            (self.update)(patch).await.map_err(failure)?;
            self.get().await
        }
        .boxed()
    }
}

type Make = Box<dyn Fn() -> Option<GitHubAppSignIn> + Send + Sync>;

pub struct AppSignIn {
    make: Make,
    made: OnceLock<Arc<GitHubAppSignIn>>,
}

impl AppSignIn {
    pub fn new(make: Make) -> Arc<Self> {
        Arc::new(Self {
            make,
            made: OnceLock::new(),
        })
    }

    /// Made at the first question, as the services come after this server starts to answer.
    pub fn of_this_server(read: ReadSettings, update: UpdateSettings) -> Arc<Self> {
        Self::new(Box::new(move || {
            let services = made_services()?;
            let http_client = Arc::clone(&services.source_control.github.http_client);
            Some(GitHubAppSignIn::make(Dependencies {
                settings: Arc::new(SettingsHere {
                    read: Arc::clone(&read),
                    update: Arc::clone(&update),
                }),
                http_client: over_http(http_client),
                client_id: feature_flags::layer(&host_process::environment())
                    .0
                    .github_app_client_id,
                now: Arc::new(|| now_millis() as f64),
                sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
            }))
        }))
    }

    fn sign_in(&self) -> Option<Arc<GitHubAppSignIn>> {
        if let Some(made) = self.made.get() {
            return Some(Arc::clone(made));
        }
        let made = Arc::new((self.make)()?);
        Some(Arc::clone(self.made.get_or_init(|| made)))
    }

    pub fn answer(
        self: &Arc<Self>,
        tag: &str,
        payload: &Value,
    ) -> Option<BoxFuture<'static, Answer>> {
        let (owner, input) = (Arc::clone(self), payload.clone());
        let (refused, answer) = match tag {
            "githubAppToken" => (FAILED, async move { owner.token(&input).await }.boxed()),
            "githubAppSaveSignIn" => (NOT_SAVED, async move { owner.save(&input).await }.boxed()),
            _ => return None,
        };
        let answered = async move {
            // A task of its own: whoever stops waiting must not stop a refresh between GitHub's
            // answer and the save.
            let answer = tokio::spawn(answer).await.ok().flatten();
            answer.ok_or_else(|| refused.to_owned())
        };
        Some(answered.boxed())
    }

    async fn token(&self, input: &Value) -> Option<Value> {
        let sign_in = self.sign_in()?;
        let host = input["host"].as_str()?;
        if let Some(rejected) = input.get("rejected") {
            sign_in.invalidate(host, rejected.as_str()?).await;
        }
        let token = sign_in.token(host).await.ok()?;
        Some(json!({ "token": token }))
    }

    async fn save(&self, input: &Value) -> Option<Value> {
        let sign_in = self.sign_in()?;
        let session = match input.get("session")? {
            Value::Null => None,
            session => Some(session.as_str()?),
        };
        sign_in.save(input["host"].as_str()?, session).await.ok()?;
        Some(Value::Null)
    }
}
