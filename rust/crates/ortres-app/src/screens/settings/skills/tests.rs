#![allow(clippy::unwrap_used)]

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

// `gpui_kit::*` brings its own `test` macro.
use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

use super::*;
use crate::data::{Data, EnvironmentTransport};

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap()
}

#[test]
fn only_a_skill_the_library_lacks_can_be_added() {
    let library = json!({ "skills": [
        { "name": "Notes", "slug": "team-notes", "origin": "library" },
        { "name": "Release", "slug": "release", "origin": "harness" },
    ] });
    let can_add = |name: &str, slug: &str, origin: &str| {
        let skill = json!({ "name": name, "slug": slug, "origin": origin });
        rules::can_add(&library, &skill)
    };
    assert!(can_add("Release", "release", "harness"));
    assert!(!can_add("notes", "other", "project"));
    assert!(!can_add("Other", "Team-Notes", "project"));
    assert!(!can_add("Release", "release", "library"));
}

#[test]
fn a_server_of_a_harness_is_named_with_its_file() {
    let server = |origin: &str, source: &str| json!({ "name": "docs", "origin": origin, "source": source, "path": "/home/.x.json" });
    let (claude, library) = (
        server("harness", "Claude Code"),
        server("library", "Library"),
    );
    assert!(!rules::is_shared_server(&claude) && rules::can_remove(&claude));
    assert!(!rules::can_switch(&claude) && rules::can_switch(&library));
    assert!(rules::can_switch(&server("harness", "Kilo Code")));
    assert!(!rules::can_remove(&server("harness", "Codex")));
    assert!(!rules::can_remove(&server("project", "Project")));
    let input = |server| rules::server_input(server, &json!([]));
    assert_eq!(input(&claude)["path"], "/home/.x.json");
    assert!(input(&library).get("path").is_none());
}

#[test]
fn an_update_is_found_by_the_name_the_marketplace_installs_under() {
    let marketplace = json!({ "items": [
        { "id": "x:Org/My  Skill", "category": "skill", "installation": { "updateAvailable": true } },
        { "id": "x:plain", "category": "mcp", "installation": { "updateAvailable": true } },
        { "id": "x:old", "category": "skill", "installation": { "updateAvailable": false } },
    ] });
    let update = |slug: &str| rules::update_item(&marketplace, &json!({ "slug": slug }));
    assert_eq!(update("org-my-skill"), Some("x:Org/My  Skill"));
    assert_eq!([update("plain"), update("old")], [None, None]);
}

#[test]
fn an_older_server_asks_for_a_restart() {
    let said = |error| rules::failure(error, copy::THE_SCAN_FAILED);
    assert_eq!(
        said("Unknown request tag: x"),
        copy::RESTART_REQUIRED_MESSAGE
    );
    assert_eq!(said(""), copy::THE_SCAN_FAILED);
    assert_eq!(said("No such folder"), "No such folder");
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(json!({ "settings": {} })))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let answer = match method.as_str() {
            "server.listAgentAssets" => recorded()["library"].take(),
            "marketplace.list" => recorded()["marketplace"].take(),
            "server.removeAgentSkill" => json!({ "skills": [], "libraryPath": "/app/library" }),
            _ => json!({}),
        };
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async { Ok(answer) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn a_removed_skill_is_named_by_its_folder(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let (screen, window) = cx.add_window_view(|_, cx| SkillsScreen::new(cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        let skill = recorded()["library"]["skills"][0].take();
        screen.remove_skill(&skill, cx);
        screen.remove_skill(&skill, cx);
    });
    window.run_until_parked();
    let calls = server.calls.lock().unwrap();
    let removed: Vec<_> = calls
        .iter()
        .filter(|(method, _)| method == "server.removeAgentSkill")
        .collect();
    assert_eq!(removed.len(), 1);
    let expected = json!({ "slug": "release-checklist", "projectRoots": [] });
    assert_eq!(removed[0].1, expected);
}
