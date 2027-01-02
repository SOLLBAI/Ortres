#![allow(dead_code)]

//! `requiredScopesForRpcCall` of `apps/server/src/auth/RpcAuthorization.ts`: the scopes one call
//! needs, from its method and its payload as the client sent it.

use std::borrow::Cow;

use ortres_orchestration::command_policy::{MessageInput, is_provider_sign_out_prompt};
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::assets::asset_url_rpc;
use crate::auth::environment_auth::mcp_client_scopes;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::git_prepare_pull_request_thread::PreparePullRequestThreadInput;
use crate::guest_share_rpc;
use crate::methods::require_scope;
use crate::rpc_scopes::{PAYLOAD_SCOPED_METHODS, required_scope};
use crate::secrets::secret_request_rpc;
use crate::server_settings_codec::patch::{decode_client_patch, decode_instance_mutation};
use crate::server_update_settings::scopes as settings_scopes;
use crate::settings_secret_value::is_secret_reference;

const ACCESS: &str = "access:write";
const DIAGNOSTICS: &str = "diagnostics:read";
const MAINTAIN: &str = "environment:maintain";
const OPERATE: &str = "orchestration:operate";
const PROVIDERS: &str = "providers:manage";
const READ: &str = "orchestration:read";
const SETTINGS: &str = "settings:write";
const SOURCE_CONTROL: &str = "source-control:write";

/// The `type` of each member of `OrchestrationV2Command`, sorted.
const COMMAND_TYPES: &[&str] = &[
    "checkpoint.rollback",
    "delegated_task.completion-delivery.acknowledge",
    "delegated_task.completion-delivery.dispose",
    "delegated_task.request",
    "delegated_task.wake-policy",
    "message.dispatch",
    "notification.delivery.accept",
    "prepared-run.fail",
    "prepared-run.progress",
    "prepared-run.release",
    "prepared-run.retry",
    "provider-session.detach",
    "provider.switch",
    "queue.resume",
    "queued-message.promote-to-steer",
    "queued-run.cancel",
    "queued-run.edit",
    "queued-run.reorder",
    "queued-run.start",
    "run.interrupt",
    "runtime-request.respond",
    "subagent.stop",
    "thread.active.reorder",
    "thread.archive",
    "thread.auto-settle",
    "thread.auto-settle.set",
    "thread.create",
    "thread.created.record",
    "thread.delete",
    "thread.fork",
    "thread.group.set",
    "thread.guest-message.dismiss",
    "thread.guest-share.close",
    "thread.interaction-mode.set",
    "thread.issue.link",
    "thread.issue.unlink",
    "thread.mark-unread",
    "thread.merge_back",
    "thread.metadata.update",
    "thread.model-selection.set",
    "thread.pin",
    "thread.pin.reorder",
    "thread.pull-request-link.sync",
    "thread.pull-request.link",
    "thread.pull-request.sync",
    "thread.pull-request.unlink",
    "thread.pull-request.watch",
    "thread.runtime-mode.set",
    "thread.settle",
    "thread.snooze",
    "thread.stop",
    "thread.tag.set",
    "thread.title.regeneration.complete",
    "thread.unarchive",
    "thread.unpin",
    "thread.unsettle",
    "thread.unsnooze",
    "thread.user-input.dismiss",
    "thread.visit",
];

/// The scopes in the order Node checks them, so the first one missing is the one to name.
///
/// `None` must be refused: the method is unknown, or the payload does not show what decides its
/// scopes. A list does not mean that the rest of the payload is valid.
pub fn required_scopes(method: &str, payload: &Value) -> Option<Vec<Cow<'static, str>>> {
    if PAYLOAD_SCOPED_METHODS.binary_search(&method).is_err() {
        return required_scope(method).map(|scope| vec![Cow::Borrowed(scope)]);
    }
    let scopes = match method {
        "assets.createUrl" => {
            let resource = asset_url_rpc::read_create_url(payload)?;
            vec![asset_url_rpc::required_scope(&resource)]
        }
        "device.easAccount" => with_credential(payload.as_object()?.get("accessToken"))?,
        "device.simlockIdentity" => with_credential(payload.as_object()?.get("agentToken"))?,
        "git.preparePullRequestThread" => {
            let input = PreparePullRequestThreadInput::read(payload)?;
            let launches = !input.local && input.thread_id.is_some();
            with(SOURCE_CONTROL, launches, OPERATE)
        }
        "git.runStackedAction" => with(SOURCE_CONTROL, reads_the_thread(payload)?, READ),
        "guestShare.create" => {
            guest_share_rpc::read_create(payload)?;
            guest_share_rpc::REQUIRED_SCOPES.to_vec()
        }
        "orchestration.dispatchCommand" => with(OPERATE, command_signs_out(payload)?, PROVIDERS),
        "orchestration.launchThread" => {
            let signs_out = match payload.as_object()?.get("initialMessage") {
                None => false,
                Some(message) => message_signs_out(message)?,
            };
            with(OPERATE, signs_out, PROVIDERS)
        }
        "peerLinks.pairLink" => return pair_link(payload),
        "projects.mutate" => with(OPERATE, changes_scripts(payload)?, SETTINGS),
        "secrets.answerRequest" => {
            let answer = secret_request_rpc::read_answer(payload)?;
            secret_request_rpc::required_scopes(&answer).to_vec()
        }
        "server.listTextGeneratorModels" => {
            let credential = match payload.as_object()?.get("config") {
                None => None,
                Some(config) => config.as_object()?.get("apiKey"),
            };
            with_credential(credential)?
        }
        "server.retryResourceMonitor" => vec![MAINTAIN, DIAGNOSTICS],
        "server.updateSettings" => update_settings(payload)?,
        _ => return None,
    };
    Some(scopes.into_iter().map(Cow::Borrowed).collect())
}

/// The first scope of the call that `scopes` lack. A payload that does not show what it needs is
/// judged by the scope of its method. `None` too for a method that nobody knows.
pub fn missing_scope(method: &str, payload: &Value, scopes: &[String]) -> Option<Failure> {
    let needed = required_scopes(method, payload)
        .or_else(|| required_scope(method).map(|scope| vec![Cow::Borrowed(scope)]))?;
    needed
        .iter()
        .find_map(|scope| require_scope(scopes, scope).err())
}

fn with(scope: &'static str, needs_more: bool, more: &'static str) -> Vec<&'static str> {
    if needs_more {
        vec![scope, more]
    } else {
        vec![scope]
    }
}

/// These methods send the credential to a URL the caller names. Only a `SettingsSecretValue`
/// field can hold a reference: Node's decoding drops every field it does not know.
fn with_credential(credential: Option<&Value>) -> Option<Vec<&'static str>> {
    let names_a_secret = match credential {
        None | Some(Value::String(_)) => false,
        Some(value) => {
            is_secret_reference(value)?;
            true
        }
    };
    Some(with(SETTINGS, names_a_secret, PROVIDERS))
}

fn reads_the_thread(payload: &Value) -> Option<bool> {
    let opens_pull_request = match payload.get("action")?.as_str()? {
        "create_pr" | "commit_push_pr" => true,
        "commit" | "push" | "commit_push" => false,
        _ => return None,
    };
    let has_thread = match payload.get("threadId") {
        None => false,
        Some(id) => {
            if js_trim(id.as_str()?).is_empty() {
                return None;
            }
            true
        }
    };
    Some(opens_pull_request && has_thread)
}

/// `sendsProviderSignOutPrompt`. An edit without `attachments` keeps the queued ones, which the
/// payload does not show; the message intake decides that case.
fn command_signs_out(command: &Value) -> Option<bool> {
    match command.get("type")?.as_str()? {
        "message.dispatch" => message_signs_out(command),
        "queued-run.edit" if command.get("attachments").is_none() => {
            command.get("text")?.as_str().map(|_| false)
        }
        "queued-run.edit" => message_signs_out(command),
        "delegated_task.request" => command.get("task")?.as_str().map(is_sign_out),
        kind => COMMAND_TYPES.binary_search(&kind).ok().map(|_| false),
    }
}

fn message_signs_out(message: &Value) -> Option<bool> {
    let text = message.get("text")?.as_str()?;
    let attachments = message.get("attachments")?.as_array()?;
    Some(attachments.is_empty() && is_sign_out(text))
}

fn is_sign_out(text: &str) -> bool {
    is_provider_sign_out_prompt(&MessageInput {
        text: text.to_owned(),
        attachments: Vec::new(),
    })
}

/// The caller gets back a credential it can spend itself, so it must hold what that one holds.
fn pair_link(payload: &Value) -> Option<Vec<Cow<'static, str>>> {
    let access = AuthMcpClientAccess::parse(payload.get("access")?.as_str()?)?;
    let held = mcp_client_scopes(access).into_iter().map(Cow::<str>::Owned);
    Some(std::iter::once(Cow::Borrowed(ACCESS)).chain(held).collect())
}

/// The host runs project scripts, so even an empty list counts as choosing them.
fn changes_scripts(mutation: &Value) -> Option<bool> {
    match mutation.get("type")?.as_str()? {
        "project.delete" => Some(false),
        "project.create" | "project.update" => match mutation.get("scripts") {
            None => Some(false),
            Some(scripts) => scripts.as_array().map(|_| true),
        },
        _ => None,
    }
}

fn update_settings(payload: &Value) -> Option<Vec<&'static str>> {
    let patch = decode_client_patch(payload.get("patch")?)?;
    let mutates_instance = match payload.get("providerInstanceMutation") {
        None => false,
        Some(mutation) => {
            decode_instance_mutation(mutation)?;
            true
        }
    };
    Some(settings_scopes::required(&patch, mutates_instance))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    // Both written by `apps/server/scripts/rust-rpc-scopes-golden.ts`, from the cases.
    const CASES: &str = include_str!("../../../fixtures/auth/rpc-call-scopes/cases.json");
    const NODE: &str = include_str!("../../../fixtures/auth/rpc-call-scopes/node.json");

    fn answer(method: &str, payload: &Value) -> Value {
        json!(required_scopes(method, payload))
    }

    #[test]
    fn answers_each_recorded_call_as_node_does() {
        let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
        let node: Value = serde_json::from_str(NODE).unwrap();
        let expected = node["answers"].as_array().unwrap();
        assert_eq!(cases.len(), expected.len());
        for (case, expected) in cases.iter().zip(expected) {
            let method = case["method"].as_str().unwrap();
            assert_eq!(&answer(method, &case["payload"]), expected, "{case}");
        }
    }

    #[test]
    fn records_every_payload_scoped_method() {
        let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
        for method in PAYLOAD_SCOPED_METHODS {
            assert!(
                cases.iter().any(|case| case["method"] == *method),
                "{method}"
            );
        }
    }

    #[test]
    fn knows_every_command_and_no_other() {
        let node: Value = serde_json::from_str(NODE).unwrap();
        let commands = node["commands"].as_object().unwrap();
        let types: Vec<&str> = commands.keys().map(String::as_str).collect();
        assert_eq!(COMMAND_TYPES, types);
        for (kind, expected) in commands {
            let command =
                json!({ "type": kind, "text": "hello", "task": "hello", "attachments": [] });
            assert_eq!(
                &answer("orchestration.dispatchCommand", &command),
                expected,
                "{kind}"
            );
        }
    }

    #[test]
    fn takes_other_methods_from_the_table_and_refuses_unknown_ones() {
        assert_eq!(
            answer("terminal.write", &Value::Null),
            json!(["terminal:operate"])
        );
        assert_eq!(required_scopes("nope.method", &json!({})), None);
        assert_eq!(required_scopes("", &json!({})), None);
    }

    #[test]
    fn refuses_payloads_that_are_not_objects() {
        // Its scopes do not depend on the payload.
        let fixed = "server.retryResourceMonitor";
        for method in PAYLOAD_SCOPED_METHODS.iter().filter(|name| **name != fixed) {
            for payload in [Value::Null, json!([]), json!("x"), json!(1)] {
                assert_eq!(
                    required_scopes(method, &payload),
                    None,
                    "{method} {payload}"
                );
            }
        }
    }

    #[test]
    fn refuses_what_it_cannot_read_instead_of_asking_for_less() {
        let refused = [
            ("device.easAccount", json!({ "accessToken": null })),
            (
                "server.listTextGeneratorModels",
                json!({ "id": "g", "config": null }),
            ),
            (
                "projects.mutate",
                json!({ "type": "project.update", "scripts": null }),
            ),
            (
                "git.runStackedAction",
                json!({ "action": "create_pr", "threadId": null }),
            ),
            (
                "orchestration.launchThread",
                json!({ "initialMessage": null }),
            ),
            (
                "orchestration.dispatchCommand",
                json!({ "type": "queued-run.edit", "text": "/logout", "attachments": null }),
            ),
            (
                "server.updateSettings",
                json!({ "patch": { "aSettingOfANewerBuild": true } }),
            ),
        ];
        for (method, payload) in refused {
            assert_eq!(
                required_scopes(method, &payload),
                None,
                "{method} {payload}"
            );
        }
    }
}
