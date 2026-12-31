use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{RpcError, RpcStream};
use serde_json::json;

use super::*;
use crate::data::EnvironmentTransport;

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(
            json!({ "settings": { "keepAwakeWhileAgentsWork": false } }),
        ))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(json!({ "ok": true })) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[derive(Default)]
struct Screen {
    answer: Option<Result<Value, String>>,
}

#[gpui_kit::test]
fn a_call_reaches_the_active_server_and_comes_back_to_the_screen(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    let screen = cx.update(|cx| cx.new(|_| Screen::default()));
    screen.update(cx, |_, cx| {
        call(
            cx,
            "server.updateSettings",
            json!({ "patch": {} }),
            |this: &mut Screen, answer, _| {
                this.answer = Some(answer.map_err(|error| error.to_string()));
            },
        );
    });
    cx.run_until_parked();
    assert_eq!(
        *server.calls.lock().unwrap(),
        [("server.updateSettings".to_owned(), json!({ "patch": {} }))]
    );
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.answer, Some(Ok(json!({ "ok": true }))));
    });
    cx.update(|cx| {
        let live = Live::get(cx).unwrap();
        assert_eq!(live.connection(), Some(ConnectionStatus::Connected));
        let config = live.server_config().unwrap();
        assert_eq!(config["settings"]["keepAwakeWhileAgentsWork"], json!(false));
    });
}

#[gpui_kit::test]
fn a_call_without_a_server_says_so(cx: &mut TestAppContext) {
    let screen = cx.update(|cx| cx.new(|_| Screen::default()));
    screen.update(cx, |_, cx| {
        call(
            cx,
            "server.getSettings",
            json!({}),
            |this: &mut Screen, answer, _| {
                this.answer = Some(answer.map_err(|error| error.to_string()));
            },
        );
    });
    cx.run_until_parked();
    screen.read_with(cx, |screen, _| {
        assert_eq!(
            screen.answer,
            Some(Err("No environment is active.".to_owned()))
        );
    });
}

#[test]
fn preferences_keep_unknown_keys_and_never_overwrite_a_broken_file() {
    let folder =
        std::env::temp_dir().join(format!("ortres-app-preferences-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("client-settings.json");
    std::fs::write(&path, r#"{"future":1,"confirmThreadDelete":true}"#).unwrap();
    let (mut preferences, error) = Preferences::load(path.clone());
    assert!(error.is_none());
    preferences
        .set(&[("confirmThreadDelete", json!(false))])
        .unwrap();
    let (stored, _) = Preferences::load(path.clone());
    assert_eq!(
        stored.values(),
        &json!({ "future": 1, "confirmThreadDelete": false })
    );

    std::fs::write(&path, "not json").unwrap();
    let (mut broken, error) = Preferences::load(path.clone());
    assert!(matches!(error, Some(PreferencesError::Invalid)));
    broken.set(&[("language", json!("en"))]).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_first_start_takes_the_look_of_the_electron_app() {
    let folder = std::env::temp_dir().join(format!("ortres-app-first-look-{}", std::process::id()));
    let theirs = folder.join(".ortres").join("userdata");
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(
        theirs.join("client-settings.json"),
        r#"{"darkStyle":"oled","sidebarProjectGroupingMode":"separate","onboardingCompletedAt":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    let look = || super::preferences::of_electron_app(&folder).unwrap();
    let own = folder.join("own.json");

    let (mut first, _) = Preferences::load(own.clone());
    first.begin_with(look());
    assert_eq!(first.values()["ortres:theme-appearance-mode"], "dark");
    // A fresh install of this app still opens Welcome.
    assert!(first.values()["onboardingCompletedAt"].is_null());
    first.set(&[("darkStyle", json!("gray"))]).unwrap();

    let (mut later, _) = Preferences::load(own);
    later.begin_with(look());
    assert_eq!(later.values()["darkStyle"], "gray");
    assert_eq!(later.values()["sidebarProjectGroupingMode"], "separate");
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_server_needs_an_address_and_a_token_file() {
    let parse = |args: &[&str]| Options::from_args(args.iter().map(|arg| (*arg).to_owned()));
    assert_eq!(parse(&[]), Ok(Options::default()));
    assert!(
        parse(&["--server", "http://127.0.0.1:1", "--token-file", "t"])
            .unwrap()
            .target
            .is_some()
    );
    assert_eq!(parse(&["--server", "http://127.0.0.1:1"]), Err(Usage));
    assert_eq!(parse(&["--other", "x"]), Err(Usage));
    assert!(parse(&["--background"]).unwrap().background);
    assert!(parse(&["--open", "shop"]).unwrap().open.is_some());
    assert_eq!(parse(&["--open"]), Err(Usage));
    assert_eq!(parse(&["--open", "shop", "--quit"]), Err(Usage));
    let server = ["--server", "a", "--token-file", "t", "--open", "shop"];
    assert_eq!(parse(&server), Err(Usage));
}

#[test]
fn saved_environments_are_replaced_in_place_and_a_broken_file_is_kept() {
    let folder = std::env::temp_dir().join(format!("ortres-app-saved-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(saved::FILE);
    let environment = |id: &str, token: &str| {
        SavedEnvironment::new(
            id.to_owned(),
            "Build server".to_owned(),
            "http://127.0.0.1:1".to_owned(),
            &ortres_client::connection::AccessToken::new(token),
        )
    };
    let (mut saved, error) = SavedEnvironments::load(path.clone());
    assert!(error.is_none());
    saved.put(environment("a", "first"));
    saved.put(environment("b", "second"));
    saved.put(environment("a", "third"));
    saved.save().unwrap();
    let (stored, _) = SavedEnvironments::load(path.clone());
    let tokens: Vec<_> = stored.list.iter().map(SavedEnvironment::token).collect();
    assert_eq!(tokens, ["third", "second"]);

    std::fs::write(&path, "not json").unwrap();
    let (mut broken, error) = SavedEnvironments::load(path.clone());
    assert!(matches!(error, Some(PreferencesError::Invalid)));
    broken.put(environment("a", "first"));
    broken.save().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    std::fs::remove_dir_all(&folder).unwrap();
}

fn server(id: &str) -> Arc<Named> {
    Arc::new(Named(id.to_owned()))
}

/// A server that only says who it is.
struct Named(String);

impl EnvironmentTransport for Named {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(
            json!({ "environment": { "environmentId": self.0 } }),
        ))
    }
    fn call(&self, _: String, _: Value) -> Reply<Value> {
        let id = self.0.clone();
        Box::pin(async move { Ok(json!(id)) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[test]
fn a_server_reached_twice_is_one_environment() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let data = Data::new(runtime.handle(), || {});
    data.add_transport("same", server("same"), None);
    data.add_transport(LOCAL_ENVIRONMENT, server("same"), None);
    data.add_transport("other", server("other"), None);
    let environments = data.environments();
    let ids: Vec<&str> = environments.iter().map(|it| it.id()).collect();
    assert_eq!(ids, [LOCAL_ENVIRONMENT, "other"]);
}

#[test]
fn the_page_shown_picks_the_environment_and_a_request_keeps_it() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server("own"), None);
    data.add_transport("other", server("other"), None);

    data.focus(Some("other"));
    let held = data.pinned();
    data.focus(Some("own"));

    assert_eq!(data.active_id().as_deref(), Some(LOCAL_ENVIRONMENT));
    assert_eq!(held.active_id().as_deref(), Some("other"));
    assert_eq!(
        data.environment(Some("own")).unwrap().id(),
        LOCAL_ENVIRONMENT
    );
    data.focus(None);
    assert_eq!(data.active_id().as_deref(), Some(LOCAL_ENVIRONMENT));
}

#[test]
fn routes_are_kept_in_the_order_they_are_tried() {
    use ortres_client::connection::AccessToken;

    let token = AccessToken::new("token");
    let public = "https://ortres.example.com".to_owned();
    let mut saved = SavedEnvironment::new("id".to_owned(), "Box".to_owned(), public, &token);
    let lan = "http://192.168.1.20:3773";
    saved.add_route(lan, &token);
    saved.add_route(lan, &AccessToken::new("newer"));
    assert_eq!(
        saved.addresses().collect::<Vec<_>>(),
        [lan, "https://ortres.example.com"]
    );
    let text = serde_json::to_string(&saved).unwrap();
    assert!(serde_json::from_str::<SavedEnvironment>(&text).is_ok_and(|read| read == saved));
    saved.remove_route(lan);
    saved.remove_route("https://ortres.example.com");
    assert_eq!(
        saved.addresses().collect::<Vec<_>>(),
        ["https://ortres.example.com"]
    );
}

#[gpui_kit::test]
fn a_route_is_removed_and_the_last_one_stays(cx: &mut TestAppContext) {
    use ortres_client::connection::AccessToken;

    let token = AccessToken::new("token");
    let first = "http://192.168.1.20:3773";
    let second = "https://ortres.example.com";
    let mut saved = SavedEnvironment::new("id".into(), "Box".into(), first.into(), &token);
    saved.add_route(second, &token);
    saved.enabled = false;
    cx.update(|cx| {
        let mut live = Live::offline();
        live.saved.put(saved);
        cx.set_global(live);
        let addresses = |cx: &App| {
            let saved = &Live::get(cx).unwrap().saved()[0];
            saved.addresses().map(str::to_owned).collect::<Vec<_>>()
        };
        remove_route(cx, "id", first).unwrap();
        assert_eq!(addresses(cx), [second]);
        remove_route(cx, "id", second).unwrap();
        assert_eq!(addresses(cx), [second]);
    });
}

#[gpui_kit::test]
fn trust_holds_for_the_addresses_it_was_given_for(cx: &mut TestAppContext) {
    use ortres_client::connection::AccessToken;

    use crate::data::RoutingPermission;

    let token = AccessToken::new("token");
    let first = "http://192.168.1.20:3773";
    let mut saved = SavedEnvironment::new("id".into(), "Box".into(), first.into(), &token);
    saved.enabled = false;
    cx.update(|cx| {
        let mut live = Live::offline();
        live.saved.put(saved);
        cx.set_global(live);
        let held = |cx: &App| Live::get(cx).unwrap().routing_permission("id");
        set_routing_permission(cx, "id", Some(RoutingPermission::Read)).unwrap();
        assert_eq!(held(cx), Some(RoutingPermission::Read));
        set_routing_permission(cx, "id", None).unwrap();
        assert_eq!(held(cx), None);
        set_routing_permission(cx, "id", Some(RoutingPermission::ReadWrite)).unwrap();
        cx.update_global::<Live, _>(|live, _| {
            live.saved.list[0].add_route("https://ortres.example.com", &token);
        });
        assert_eq!(held(cx), None);
    });
}
