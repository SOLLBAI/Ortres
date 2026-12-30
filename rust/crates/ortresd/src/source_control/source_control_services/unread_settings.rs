//! What a client gets on a server without Node while its settings cannot be read: which file and
//! why, in an error that the method declares.

use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use serde_json::{Value, json};

use crate::pull_request::pull_request_service::verdict_labels::operation_error_caused_by;
use crate::server_settings;

const OPERATION: &str = "readSettings";

/// `left`, the hand-back, where Node answers instead.
pub fn refusal(method: &str, payload: &Value, left: Failure) -> Failure {
    match server_settings::unread() {
        Some(error) => told(method, payload, &error),
        None => left,
    }
}

/// `message` of a `ServerSettingsError` about a read.
fn message_of(error: &Value) -> String {
    let field = |key: &str| error[key].as_str();
    let provider = field("providerInstanceId").map(|id| format!(" for provider {id}"));
    let variable = field("environmentVariable");
    let variable = variable.map(|name| format!(" and environment variable {name}"));
    format!(
        "Server settings {} failed{}{} at {}.",
        field("operation").unwrap_or_default(),
        provider.unwrap_or_default(),
        variable.unwrap_or_default(),
        field("settingsPath").unwrap_or_default(),
    )
}

fn told(method: &str, payload: &Value, error: &Value) -> Failure {
    let message = message_of(error);
    let cause = error_defect("ServerSettingsError", &message);
    let (family, name) = method.split_once('.').unwrap_or((method, method));
    let error = match (family, name) {
        ("pullRequests", _) => operation_error_caused_by(
            OPERATION,
            "Source control repository access settings could not be read.",
            cause,
        ),
        ("issues", _) => json!({
            "_tag": "IssueOperationError",
            "operation": OPERATION,
            "detail": message,
        }),
        ("issueTrackers", _) => json!({
            "_tag": "IssueTrackerConnectionError",
            // As Node names it for what is about no single tracker.
            "tracker": payload["tracker"].as_str().unwrap_or("none"),
            "reason": "failed",
            "detail": message,
        }),
        ("git", _) => json!({
            "_tag": "GitManagerError",
            "operation": name,
            "cwd": payload["cwd"],
            "detail": message,
        }),
        ("projectClone", _)
        | ("sourceControl", "cloneRepository" | "lookupRepository" | "publishRepository") => {
            json!({
                "_tag": "SourceControlRepositoryError",
                "provider": payload["provider"].as_str().unwrap_or("unknown"),
                "operation": name,
                "detail": message,
            })
        }
        // These declare no error that fits.
        _ => return Failure::Die(cause),
    };
    Failure::Fail(error)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn names_the_settings_file_in_an_error_of_the_method() {
        let error = json!({
            "_tag": "ServerSettingsError",
            "settingsPath": "/home/settings.json",
            "operation": "read-file",
        });
        let message = "Server settings read-file failed at /home/settings.json.";
        let told = |method: &str, payload: Value| told(method, &payload, &error);
        assert_eq!(
            told("pullRequests.list", json!({})),
            Failure::Fail(json!({
                "_tag": "PullRequestOperationError",
                "operation": "readSettings",
                "detail": "Source control repository access settings could not be read.",
                "cause": { "name": "ServerSettingsError", "message": message },
            }))
        );
        assert_eq!(
            told("issues.list", json!({})),
            Failure::Fail(json!({
                "_tag": "IssueOperationError", "operation": "readSettings", "detail": message,
            }))
        );
        for (payload, tracker) in [
            (json!({}), "none"),
            (json!({ "tracker": "linear" }), "linear"),
        ] {
            assert_eq!(
                told("issueTrackers.connect", payload),
                Failure::Fail(json!({
                    "_tag": "IssueTrackerConnectionError",
                    "tracker": tracker,
                    "reason": "failed",
                    "detail": message,
                }))
            );
        }
        assert_eq!(
            told("git.runStackedAction", json!({ "cwd": "/a" })),
            Failure::Fail(json!({
                "_tag": "GitManagerError",
                "operation": "runStackedAction",
                "cwd": "/a",
                "detail": message,
            }))
        );
        let repository = |operation: &str, provider: &str| {
            Failure::Fail(json!({
                "_tag": "SourceControlRepositoryError",
                "provider": provider,
                "operation": operation,
                "detail": message,
            }))
        };
        let gitlab = json!({ "provider": "gitlab" });
        assert_eq!(
            told("sourceControl.publishRepository", gitlab),
            repository("publishRepository", "gitlab")
        );
        assert_eq!(
            told("projectClone.start", json!({})),
            repository("start", "unknown")
        );
        assert_eq!(
            told("server.discoverSourceControl", Value::Null),
            Failure::Die(json!({ "name": "ServerSettingsError", "message": message }))
        );
    }

    #[test]
    fn names_the_secret_that_could_not_be_read() {
        let error = json!({
            "settingsPath": "/s",
            "operation": "read-secret",
            "providerInstanceId": "codex",
            "environmentVariable": "KEY",
        });
        assert_eq!(
            message_of(&error),
            "Server settings read-secret failed for provider codex and environment variable KEY at /s."
        );
    }

    #[test]
    fn leaves_the_request_to_node_where_node_has_the_settings() {
        let left = crate::methods::hand_back();
        assert_eq!(refusal("issues.list", &json!({}), left.clone()), left);
    }
}
