#![allow(dead_code)]

//! Port of `packages/provider-noname/src/bridge.ts`: `t3 noname-acp` speaks ACP on stdio and drives
//! a NoName server over HTTP.

use std::convert::Infallible;
use std::sync::Arc;

use ortres_shared::js_text::js_trim;

use super::server_bridge::{
    AcpAgent, AcpRequestError, NoNameAcpBridgeOptions, register_no_name_acp_bridge,
};
use super::server_status::MakeNoNameClient;
use super::settings::NONAME_DEFAULT_SERVER_URL;

pub const NONAME_URL_ENV: &str = "T3_NONAME_URL";

/// Serves `agent` until the process ends; `url` is the value of [`NONAME_URL_ENV`].
async fn program<A: AcpAgent>(
    url: Option<&str>,
    make_no_name_client: &MakeNoNameClient,
    agent: &A,
) -> Result<Infallible, AcpRequestError> {
    let url = match url.map(js_trim) {
        None | Some("") => NONAME_DEFAULT_SERVER_URL,
        Some(url) => url,
    };
    let options = NoNameAcpBridgeOptions {
        client: make_no_name_client(url),
        version: "1".to_owned(),
    };
    register_no_name_acp_bridge(options, agent).await?;
    std::future::pending().await
}

/// `runNoNameAcpBridgeCli`. `agent` is `EffectAcpAgent.layerStdio()`, which has no Rust port.
pub async fn run_no_name_acp_bridge_cli<A: AcpAgent>(
    make_no_name_client: MakeNoNameClient,
    agent: Arc<A>,
) -> Result<Infallible, AcpRequestError> {
    let url = std::env::var(NONAME_URL_ENV).ok();
    program(url.as_deref(), &make_no_name_client, &*agent).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use futures::FutureExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::server_bridge::{AcpAgentClient, AcpAgentHandler};
    use super::super::status_test_support::{FakeNoName, probe_services};
    use super::*;

    #[derive(Default)]
    struct Handlers(Mutex<HashMap<&'static str, AcpAgentHandler>>);

    impl Handlers {
        fn keep(&self, name: &'static str, handler: AcpAgentHandler) {
            self.0.lock().unwrap().insert(name, handler);
        }
    }

    impl AcpAgent for Handlers {
        fn handle_initialize(&self, handler: AcpAgentHandler) {
            self.keep("initialize", handler);
        }
        fn handle_create_session(&self, handler: AcpAgentHandler) {
            self.keep("createSession", handler);
        }
        fn handle_resume_session(&self, handler: AcpAgentHandler) {
            self.keep("resumeSession", handler);
        }
        fn handle_set_session_config_option(&self, handler: AcpAgentHandler) {
            self.keep("setSessionConfigOption", handler);
        }
        fn handle_cancel(&self, handler: AcpAgentHandler) {
            self.keep("cancel", handler);
        }
        fn handle_prompt(&self, handler: AcpAgentHandler) {
            self.keep("prompt", handler);
        }
        fn client(&self) -> Arc<dyn AcpAgentClient> {
            struct Unused;
            impl AcpAgentClient for Unused {
                fn session_update(&self, _: serde_json::Value) -> Answer<'_, ()> {
                    panic!("no session is open")
                }
                fn request_permission(
                    &self,
                    _: serde_json::Value,
                ) -> Answer<'_, serde_json::Value> {
                    panic!("no session is open")
                }
                fn elicit(&self, _: serde_json::Value) -> Answer<'_, serde_json::Value> {
                    panic!("no session is open")
                }
            }
            Arc::new(Unused)
        }
    }

    type Answer<'a, T> =
        std::pin::Pin<Box<dyn Future<Output = Result<T, AcpRequestError>> + Send + 'a>>;

    #[tokio::test]
    async fn serves_the_configured_server_without_ending() {
        for (url, expected) in [
            (None, "http://127.0.0.1:8890"),
            (Some("  "), "http://127.0.0.1:8890"),
            (Some(" http://10.0.0.5:9000/ "), "http://10.0.0.5:9000/"),
        ] {
            let (services, urls) = probe_services(FakeNoName::default());
            let agent = Handlers::default();
            let served = program(url, &services.make_no_name_client, &agent).now_or_never();
            assert!(served.is_none());
            assert_eq!(*urls.lock().unwrap(), [expected]);
            let initialize = Arc::clone(&agent.0.lock().unwrap()["initialize"]);
            assert_eq!(
                initialize(json!({})).await.unwrap()["info"],
                json!({ "name": "noname-acp", "version": "1" })
            );
        }
    }
}
