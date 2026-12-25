#![allow(dead_code)]

//! Port of `apps/server/src/sourceControl/SourceControlSignIn.ts`: signs the server in to a forge
//! through the forge's own app, and reads what its account did.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::forge::source_control_core::server_driver::{
    SourceControlDriverInstance, SourceControlSignIn,
};
use crate::source_control::built_in_drivers::SourceControlDrivers;

/// `SourceControlSignInInput`, also `SourceControlAppRepositoriesInput`.
#[derive(Debug, Clone, Deserialize)]
pub struct SourceControlSignInInput {
    pub provider: String,
    pub host: String,
}

/// `SourceControlAppAccessInput`, also `SourceControlStarredInput`.
#[derive(Debug, Clone, Deserialize)]
pub struct SourceControlRepositoryAccountInput {
    pub provider: String,
    pub host: String,
    pub repository: String,
}

#[derive(Clone)]
pub struct SourceControlSignInService {
    drivers: SourceControlDrivers,
}

impl SourceControlSignInService {
    pub fn new(drivers: SourceControlDrivers) -> Self {
        Self { drivers }
    }

    fn instance(&self, provider: &str) -> Option<&SourceControlDriverInstance> {
        self.drivers
            .iter()
            .find(|entry| entry.driver.kind == provider)
            .map(|entry| &entry.instance)
    }

    /// Fails with the encoded `SourceControlSignInError` for a host without an app sign-in.
    fn sign_in_for(&self, input: &SourceControlSignInInput) -> Result<&SourceControlSignIn, Value> {
        self.instance(&input.provider)
            .and_then(|instance| instance.sign_in.as_ref())
            .ok_or_else(|| {
                json!({
                    "_tag": "SourceControlSignInError",
                    "provider": input.provider,
                    "host": input.host,
                    "reason": "unsupported",
                    "detail": format!(
                        "This server cannot sign in to {}. Use a token or the host's CLI.",
                        input.provider
                    ),
                })
            })
    }

    pub async fn start(&self, input: SourceControlSignInInput) -> Result<Value, Value> {
        (self.sign_in_for(&input)?.start)(input.host).await
    }

    pub async fn wait(&self, input: SourceControlSignInInput) -> Result<Value, Value> {
        (self.sign_in_for(&input)?.wait)(input.host).await
    }

    pub async fn cancel(&self, input: SourceControlSignInInput) -> Result<(), Value> {
        (self.sign_in_for(&input)?.cancel)(input.host).await
    }

    pub async fn sign_out(&self, input: SourceControlSignInInput) -> Result<(), Value> {
        (self.sign_in_for(&input)?.sign_out)(input.host).await
    }

    pub async fn access(&self, input: SourceControlRepositoryAccountInput) -> Result<Value, Value> {
        let sign_in = self
            .instance(&input.provider)
            .and_then(|instance| instance.sign_in.as_ref());
        let status = match sign_in {
            Some(sign_in) => (sign_in.access)(input.host, input.repository).await?,
            None => json!("signed-out"),
        };
        Ok(json!({ "status": status }))
    }

    pub async fn repositories(&self, input: SourceControlSignInInput) -> Result<Value, Value> {
        let repositories = self
            .instance(&input.provider)
            .and_then(|instance| instance.sign_in.as_ref())
            .and_then(|sign_in| sign_in.repositories.as_ref());
        match repositories {
            Some(repositories) => repositories(input.host).await,
            None => Ok(json!({ "repositories": [] })),
        }
    }

    pub async fn starred(
        &self,
        input: SourceControlRepositoryAccountInput,
    ) -> Result<bool, String> {
        match self
            .instance(&input.provider)
            .and_then(|instance| instance.is_repository_starred.as_ref())
        {
            Some(starred) => starred(input.host, input.repository).await,
            None => Ok(false),
        }
    }

    pub async fn star(&self, input: SourceControlRepositoryAccountInput) -> Result<bool, String> {
        match self
            .instance(&input.provider)
            .and_then(|instance| instance.star_repository.as_ref())
        {
            Some(star) => star(input.host, input.repository).await,
            None => Ok(false),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::source_control::test_drivers;
    use std::sync::{Arc, Mutex};

    fn input(provider: &str, host: &str) -> SourceControlSignInInput {
        SourceControlSignInInput {
            provider: provider.to_owned(),
            host: host.to_owned(),
        }
    }

    fn signed_in_host() -> (SourceControlSignInService, Arc<Mutex<Vec<String>>>) {
        let signed_out = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&signed_out);
        let mut entry = test_drivers::entry("github");
        entry.instance.sign_in = Some(SourceControlSignIn {
            start: Arc::new(|_| Box::pin(std::future::pending())),
            wait: Arc::new(|_| Box::pin(std::future::pending())),
            cancel: Arc::new(|_| Box::pin(std::future::ready(Ok(())))),
            sign_out: Arc::new(move |host| {
                captured.lock().expect("lock").push(host);
                Box::pin(std::future::ready(Ok(())))
            }),
            access: Arc::new(|_, _| Box::pin(std::future::ready(Ok(json!("signed-out"))))),
            repositories: None,
        });
        (
            SourceControlSignInService::new(vec![entry].into()),
            signed_out,
        )
    }

    #[tokio::test]
    async fn signs_out_through_the_hosts_driver_sign_in() {
        let (sign_in, signed_out) = signed_in_host();
        sign_in
            .sign_out(input("github", "github.com"))
            .await
            .expect("sign out");
        assert_eq!(*signed_out.lock().expect("lock"), ["github.com"]);
    }

    #[tokio::test]
    async fn refuses_hosts_this_server_cannot_sign_in_to() {
        let (sign_in, signed_out) = signed_in_host();
        let failure = sign_in
            .sign_out(input("gitlab", "gitlab.com"))
            .await
            .expect_err("unsupported");
        assert_eq!(failure["_tag"], "SourceControlSignInError");
        assert_eq!(failure["reason"], "unsupported");
        assert!(signed_out.lock().expect("lock").is_empty());
    }
}
