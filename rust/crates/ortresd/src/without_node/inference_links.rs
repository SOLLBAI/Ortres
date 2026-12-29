//! Provider instances that are linked to an inference server. `/inference`, which their requests go
//! through, is answered by Node only, and without it an agent would use its own login. So nothing of
//! such an instance starts here.

use serde_json::{Value, json};

fn unserved(name: &str) -> String {
    format!("Inference server {name} cannot be used on a server without Node yet.")
}

/// Why no session of an instance linked to `server_id` starts. As in Node, a server that is off or
/// gone is as if it were not linked: the driver says what follows from that. Without settings
/// nobody knows, so none starts either.
pub fn refusal_of_link(settings: Option<&Value>, server_id: &str) -> Option<String> {
    let Some(settings) = settings else {
        return Some(
            "The settings of its inference server could not be read. Try again.".to_owned(),
        );
    };
    let server = settings["inferenceServers"].get(server_id)?;
    let name = server["displayName"].as_str().unwrap_or(server_id);
    (server["enabled"] == true).then(|| unserved(name))
}

/// [`refusal_of_link`] for the link that the settings give an instance.
pub fn refusal(settings: &Value, instance_id: &str) -> Option<String> {
    let instance = settings["providerInstances"].get(instance_id)?;
    refusal_of_link(Some(settings), instance["inferenceServerId"].as_str()?)
}

/// The resolution of a link as it is without `/inference`: a server that could be used waits, and
/// its instances with it.
pub fn without_gateway(resolution: Value) -> Value {
    if resolution["managed"] != true {
        return resolution;
    }
    let server = &resolution["server"];
    let name = server["displayName"]
        .as_str()
        .or(server["serverId"].as_str());
    json!({ "managed": false, "reason": unserved(name.unwrap_or_default()), "local": true })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const UNSERVED: &str = "Inference server RTX cannot be used on a server without Node yet.";

    #[test]
    fn refuses_an_instance_only_while_its_server_is_on() {
        let settings = json!({
            "inferenceServers": {
                "rtx": { "enabled": true, "displayName": "RTX" },
                "off": { "enabled": false, "displayName": "Off" },
            },
            "providerInstances": {
                "local": { "inferenceServerId": "rtx" },
                "waiting": { "inferenceServerId": "off" },
                "lost": { "inferenceServerId": "gone" },
                "cloud": {},
            },
        });
        assert_eq!(refusal(&settings, "local").as_deref(), Some(UNSERVED));
        for instance in ["waiting", "lost", "cloud", "unknown"] {
            assert_eq!(refusal(&settings, instance), None, "{instance}");
        }
        assert!(refusal_of_link(None, "rtx").is_some());
    }

    #[test]
    fn has_a_usable_server_wait() {
        let server = json!({ "serverId": "rtx", "displayName": "RTX", "models": [] });
        assert_eq!(
            without_gateway(json!({ "managed": true, "server": server })),
            json!({ "managed": false, "reason": UNSERVED, "local": true })
        );
        let disabled = json!({ "managed": false, "reason": "Disabled." });
        assert_eq!(without_gateway(disabled.clone()), disabled);
        assert_eq!(without_gateway(Value::Null), Value::Null);
    }
}
