use serde_json::json;

use super::list::{List, failure};

#[test]
fn a_listed_plugin_reads_as_the_web_writes_it() {
    let list: List = serde_json::from_value(json!({
        "pluginsDir": "/plugins",
        "plugins": [{
            "manifest": {
                "id": "notes",
                "name": "Notes",
                "version": "1.0.0",
                "runtime": { "type": "sidecar" },
                "slots": ["modal", "right-panel"],
                "subscriptions": ["*"]
            },
            "enabled": true,
            "status": "active",
            "entryUrl": "/api/m3-plugins/static/notes/index.html",
            "sidecarPort": 4100
        }]
    }))
    .unwrap_or_default();
    let plugin = &list.plugins[0];
    assert!(plugin.active());
    assert_eq!(plugin.about(), "v1.0.0 · sidecar :4100");
    assert_eq!(plugin.hooks(), "Slots: modal, right-panel · Events: *");
}

#[test]
fn a_refusal_is_worded_by_the_server_or_by_its_status() {
    let said = json!({ "ok": false, "error": "No plugin.json." });
    assert_eq!(failure(400, &said, "Install failed"), "No plugin.json.");
    assert_eq!(
        failure(500, &json!(null), "Install failed"),
        "Install failed (500)"
    );
}
