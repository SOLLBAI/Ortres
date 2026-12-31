//! `BrowserProfileReporter.ts`: a server with a browser learns this app's profiles, so that
//! agents may open them.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use super::Live;
use crate::data::{PREVIEW_OPERATE, PermissionStatus};

/// What each environment was last told, with the configuration it ran then. A restarted server
/// sends a new configuration and is told again.
type Reported = HashMap<String, (Arc<Value>, Value)>;

pub fn report_profiles(cx: &mut App) {
    let mut reported = Reported::new();
    cx.observe_global::<Live>(move |cx| report(&mut reported, cx))
        .detach();
}

fn report(reported: &mut Reported, cx: &mut App) {
    let Some(live) = Live::get(cx) else {
        return;
    };
    let Some(data) = live.data() else {
        return;
    };
    let preferences = live.preferences().values();
    let chosen = |key: &str, otherwise: Value| preferences.get(key).cloned().unwrap_or(otherwise);
    let input = json!({
        "profiles": chosen("browserProfiles", json!([])),
        "defaultProfileId": chosen("browserDefaultProfileId", json!("default")),
    });
    let mut targets = Vec::new();
    for environment in data.environments() {
        let Some(config) = environment.server_config() else {
            continue;
        };
        let may_operate = match environment.permission_status() {
            PermissionStatus::Granted(scopes) => scopes.iter().any(|held| held == PREVIEW_OPERATE),
            _ => true,
        };
        if may_operate && config["environment"]["capabilities"]["serverBrowser"] == true {
            targets.push((environment.id().to_owned(), config));
        }
    }
    reported.retain(|id, _| targets.iter().any(|(target, _)| target == id));
    for (id, config) in targets {
        let told = reported
            .get(&id)
            .is_some_and(|(last, sent)| Arc::ptr_eq(last, &config) && *sent == input);
        if told {
            continue;
        }
        reported.insert(id.clone(), (config, input.clone()));
        let payload = input.clone();
        let request = super::request(cx, move |data| async move {
            data.call(Some(&id), "preview.reportProfiles", payload)
                .await
        });
        // A report that fails is not the person's to act on.
        cx.spawn(async move |_| drop(request.await)).detach();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::pin::Pin;
    use std::sync::Mutex;

    use core::prelude::v1::test;
    use gpui_kit::TestAppContext;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

    use super::*;
    use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
    use crate::live::save_preferences;

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    struct Recorded {
        calls: Mutex<Vec<(String, Value)>>,
        config: Arc<Value>,
    }

    impl EnvironmentTransport for Recorded {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }
        fn server_config(&self) -> Option<Arc<Value>> {
            Some(self.config.clone())
        }
        fn call(&self, method: String, payload: Value) -> Reply<Value> {
            self.calls.lock().unwrap().push((method, payload));
            Box::pin(async { Ok(json!(null)) })
        }
        fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
            Box::pin(async { Err(RpcError::Disconnected) })
        }
    }

    #[gpui_kit::test]
    fn a_server_with_a_browser_is_told_the_profiles(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Recorded {
            calls: Mutex::new(Vec::new()),
            config: Arc::new(json!({
                "environment": { "capabilities": { "serverBrowser": true } },
            })),
        });
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| {
            report_profiles(cx);
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        cx.run_until_parked();
        // Another preference says nothing new about the profiles.
        cx.update(|cx| save_preferences(cx, &[("browserLinkTarget", json!("app"))]).unwrap());
        cx.run_until_parked();
        let work = json!([{ "id": "profile-work", "name": "Work", "kind": "persistent" }]);
        cx.update(|cx| save_preferences(cx, &[("browserProfiles", work.clone())]).unwrap());
        cx.run_until_parked();
        let report = |profiles: Value| {
            (
                "preview.reportProfiles".to_owned(),
                json!({ "profiles": profiles, "defaultProfileId": "default" }),
            )
        };
        assert_eq!(
            *server.calls.lock().unwrap(),
            [report(json!([])), report(work)]
        );
    }
}
