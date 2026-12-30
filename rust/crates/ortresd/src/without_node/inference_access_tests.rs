use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

#[test]
fn refreshes_the_instances_whose_server_offers_something_else() {
    let settings = json!({
        "inferenceServers": { "rtx": { "enabled": true }, "mac": { "enabled": true } },
        "providerInstances": {
            "codex": { "inferenceServerId": "rtx" },
            "opencode": { "inferenceServerId": "mac" },
            "cloud": {},
        },
    });
    let server = |id: &str, status: &str, models: &[&str]| {
        let models: Vec<Value> = models.iter().map(|id| json!({ "id": id })).collect();
        json!({
            "id": id,
            "status": status,
            "queueDepth": models.len(),
            "models": models,
            "apiProtocols": ["chat-completions", "responses"],
        })
    };
    let offers = |snapshots: &[Value]| offers_of(&settings, snapshots);
    let linked = |previous: &Offers, now: &Offers| linked_to_changed(&settings, previous, now);

    let first = offers(&[
        server("rtx", "ready", &["m"]),
        server("mac", "ready", &["m"]),
    ]);
    assert_eq!(linked(&Offers::new(), &first), ["codex", "opencode"]);
    assert_eq!(linked(&first, &first), [""; 0]);
    let more = offers(&[
        server("rtx", "ready", &["m", "n"]),
        server("mac", "ready", &["m"]),
    ]);
    assert_eq!(linked(&first, &more), ["codex"]);
    let gone = offers(&[server("rtx", "ready", &["m", "n"])]);
    assert_eq!(linked(&more, &gone), ["opencode"]);
}
