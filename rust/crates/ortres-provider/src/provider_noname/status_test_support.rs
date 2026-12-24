#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! A NoName server in memory, for the tests of its probe, its driver and its ACP bridge.

use std::future::{pending, ready};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};

use super::server_status::NoNameProbeServices;
use crate::provider_noname::server_api::{
    NoNameChatInput, NoNameEvent, NoNameHealth, NoNameModels, NoNameRequestError,
};
use crate::provider_noname::server_bridge::NoNameClient;

type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, NoNameRequestError>> + Send + 'a>>;

#[derive(Clone)]
pub struct FakeNoName {
    pub healthy: bool,
    pub hangs: bool,
    /// `NoNameModels`; null refuses the request.
    pub models: Value,
}

impl Default for FakeNoName {
    fn default() -> Self {
        Self {
            healthy: true,
            hangs: false,
            models: json!({ "providers": [] }),
        }
    }
}

fn refused(path: &str) -> NoNameRequestError {
    NoNameRequestError {
        path: path.to_owned(),
        status: None,
        detail: "refused".to_owned(),
        cause: None,
    }
}

impl NoNameClient for FakeNoName {
    fn models(&self) -> Answer<'_, NoNameModels> {
        let models = serde_json::from_value(self.models.clone());
        Box::pin(ready(models.map_err(|_| refused("/api/models"))))
    }

    fn health(&self) -> Answer<'_, NoNameHealth> {
        if self.hangs {
            return Box::pin(pending());
        }
        let health = NoNameHealth {
            ok: Some(true),
            title: None,
        };
        let answer = if self.healthy {
            Ok(health)
        } else {
            Err(refused("/api/health"))
        };
        Box::pin(ready(answer))
    }

    fn chat(
        &self,
        _input: NoNameChatInput,
    ) -> BoxStream<'static, Result<NoNameEvent, NoNameRequestError>> {
        panic!("a probe never chats")
    }

    fn approve<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        panic!("a probe never approves")
    }

    fn answer<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        panic!("a probe never answers")
    }

    fn cancel<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        panic!("a probe never cancels")
    }
}

/// Services that reach `server` at any address, with the addresses asked for. Time passes only for
/// a server that hangs.
pub fn probe_services(server: FakeNoName) -> (NoNameProbeServices, Arc<Mutex<Vec<String>>>) {
    let urls = Arc::new(Mutex::new(Vec::new()));
    let (asked, hangs) = (Arc::clone(&urls), server.hangs);
    let services = NoNameProbeServices {
        make_no_name_client: Arc::new(move |url| {
            asked.lock().unwrap().push(url.to_owned());
            Arc::new(server.clone())
        }),
        sleep: Arc::new(move |bound| {
            assert_eq!(bound.as_secs(), 5);
            if hangs {
                ready(()).boxed()
            } else {
                pending().boxed()
            }
        }),
    };
    (services, urls)
}
