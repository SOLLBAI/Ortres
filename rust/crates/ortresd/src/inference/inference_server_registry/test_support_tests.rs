//! The fakes the tests of the inference services share: a clock moved by hand, a network that
//! answers from a table, and a vault that knows one key.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::{FutureExt as _, pending, ready};
use futures::stream::{self, StreamExt as _};
use ortres_provider::provider_core::server_snapshot_probe::Sleep;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpResponse};
use crate::server_secret_resolver::{
    self, SecretProviderDriver, SecretProviderSettings, SecretResolver,
};

pub(crate) const NOW: i64 = 1_794_571_200_000;

/// `TestClock`.
#[derive(Clone)]
pub(crate) struct TestClock(Arc<watch::Sender<i64>>);

/// Lets every task run until it waits for the clock or for another task.
pub(crate) async fn settle() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

impl TestClock {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(NOW)))
    }

    pub(crate) fn now_millis(&self) -> Arc<dyn Fn() -> i64 + Send + Sync> {
        let now = self.0.clone();
        Arc::new(move || *now.borrow())
    }

    pub(crate) fn sleep(&self) -> Sleep {
        let now = self.0.clone();
        Arc::new(move |duration: Duration| {
            let mut time = now.subscribe();
            let wakes_at = *now.borrow() + i64::try_from(duration.as_millis()).unwrap();
            let clock = now.clone();
            async move {
                time.wait_for(|now| *now >= wakes_at).await.unwrap();
                drop(clock);
            }
            .boxed()
        })
    }

    /// Moves in steps, so a task that sleeps again on waking is woken again on the way.
    pub(crate) async fn adjust(&self, duration: Duration) {
        settle().await;
        let mut left = i64::try_from(duration.as_millis()).unwrap();
        while left > 0 {
            let step = left.min(1_000);
            left -= step;
            self.0.send_modify(|now| *now += step);
            settle().await;
        }
    }
}

/// One request the fake network saw.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Seen {
    pub(crate) url: String,
    pub(crate) auth: Option<String>,
}

pub(crate) type Requests = Arc<Mutex<Vec<Seen>>>;

/// What the fake network answers by URL. A string is a 200 text body, `{ statusCode }` an empty
/// answer, anything else a JSON body; `"unreachable"` fails and `"hang"` never answers.
pub(crate) type Routes = Arc<Mutex<HashMap<String, Value>>>;

pub(crate) fn respond(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: HashMap::new(),
        body: stream::iter([Ok(body.as_bytes().to_vec())]).boxed(),
    }
}

/// `missing` is the answer to a URL that `routes` lacks.
pub(crate) fn fake_http(routes: Routes, seen: Requests, missing: Value) -> HttpClient {
    Arc::new(move |request| {
        let auth = request.headers.iter();
        let auth = auth.clone().find(|(name, _)| name == "authorization");
        seen.lock().unwrap().push(Seen {
            url: request.url.clone(),
            auth: auth.map(|(_, value)| value.clone()),
        });
        let route = routes.lock().unwrap().get(&request.url).cloned();
        let route = route.unwrap_or_else(|| missing.clone());
        match &route {
            Value::String(route) if route == "hang" => pending().boxed(),
            Value::String(route) if route == "unreachable" => {
                ready(Err("fetch failed".to_owned())).boxed()
            }
            Value::String(body) => ready(Ok(respond(200, body))).boxed(),
            route => {
                let status = route.get("statusCode").and_then(Value::as_u64);
                let response = match status {
                    Some(status) => respond(u16::try_from(status).unwrap(), ""),
                    None => respond(200, &route.to_string()),
                };
                ready(Ok(response)).boxed()
            }
        }
    })
}

struct Vault;

impl SecretProviderDriver for Vault {
    fn kind(&self) -> &str {
        "fake"
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        Some(config.clone())
    }

    fn is_reference(&self, _: &str) -> bool {
        true
    }

    fn read<'a>(
        &'a self,
        _: &'a Value,
        references: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        let read = |reference: &String| (reference == "rtx#key").then(|| "resolved-key".to_owned());
        Box::pin(ready(references.iter().map(read).collect()))
    }
}

/// Knows `rtx#key` of the provider `vault`.
pub(crate) fn secrets() -> SecretResolver {
    server_secret_resolver::layer(vec![Arc::new(Vault)], || {
        let vault = SecretProviderSettings {
            kind: "fake".to_owned(),
            label: "vault".to_owned(),
            config: json!({}),
        };
        HashMap::from([("vault".to_owned(), vault)])
    })
}
