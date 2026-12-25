#![allow(dead_code)]

//! The marketplace RPCs that change the library: the handlers at `WS_METHODS.marketplaceInstall`
//! and below in apps/server/src/ws.ts. `marketplace.subscribe` is `stream_changes`.

use std::sync::Arc;

use ortres_protocol::Failure;
use serde_json::{Value, json};

use super::{Assignment, Credentials, MarketplaceManager, is_plain_key};
use crate::marketplace::SCOPES;
use crate::methods::{HandBack, hand_back_because, is_untrimmed};

pub const MARKETPLACE_INSTALL: &str = "marketplace.install";
pub const MARKETPLACE_CONFIGURE: &str = "marketplace.configure";
pub const MARKETPLACE_ASSIGN: &str = "marketplace.assign";
pub const MARKETPLACE_SET_ENABLED: &str = "marketplace.setEnabled";
pub const MARKETPLACE_SET_TOOL: &str = "marketplace.setTool";
pub const MARKETPLACE_TEST: &str = "marketplace.test";
pub const MARKETPLACE_UPDATE: &str = "marketplace.update";
pub const MARKETPLACE_UNINSTALL: &str = "marketplace.uninstall";
pub const MARKETPLACE_SUBSCRIBE: &str = "marketplace.subscribe";

pub const UNARY: [&str; 8] = [
    MARKETPLACE_INSTALL,
    MARKETPLACE_CONFIGURE,
    MARKETPLACE_ASSIGN,
    MARKETPLACE_SET_ENABLED,
    MARKETPLACE_SET_TOOL,
    MARKETPLACE_TEST,
    MARKETPLACE_UPDATE,
    MARKETPLACE_UNINSTALL,
];

fn text(payload: &Value, key: &str) -> Option<String> {
    let text = payload.get(key)?.as_str()?;
    (!text.is_empty() && is_untrimmed(text)).then(|| text.to_owned())
}

fn flag(payload: &Value, key: &str) -> Option<bool> {
    payload.get(key)?.as_bool()
}

fn ids(payload: &Value, key: &str) -> Option<Vec<String>> {
    (payload.get(key)?.as_array()?.iter())
        .map(|id| {
            let id = id.as_str()?;
            (!id.is_empty() && is_untrimmed(id)).then(|| id.to_owned())
        })
        .collect()
}

fn key_values(payload: &Value, key: &str) -> Option<Credentials> {
    (payload.get(key)?.as_array()?.iter())
        .map(|entry| {
            let key = text(entry, "key").filter(|key| is_plain_key(key))?;
            Some((key, entry.get("value")?.as_str()?.to_owned()))
        })
        .collect()
}

fn assignment(payload: &Value) -> Option<Assignment> {
    Some(Assignment {
        scope: text(payload, "scope").filter(|scope| SCOPES.contains(&scope.as_str()))?,
        project_ids: ids(payload, "projectIds")?,
        agent_ids: ids(payload, "agentIds")?,
    })
}

enum Call {
    Install {
        assignment: Assignment,
        credentials: Credentials,
    },
    Configure {
        credentials: Credentials,
    },
    Assign {
        assignment: Assignment,
    },
    SetEnabled {
        enabled: bool,
    },
    SetTool {
        tool_name: String,
        enabled: bool,
    },
    Test,
    Update,
    Uninstall,
}

/// The method's input struct in packages/contracts/src/marketplace.ts; `None` for anything it
/// would reject or rewrite.
fn read(tag: &str, payload: &Value) -> Option<(String, Call)> {
    let item_id = text(payload, "itemId").filter(|id| is_plain_key(id))?;
    let credentials = || {
        key_values(payload, "configuration")?;
        key_values(payload, "credentials")
    };
    let call = match tag {
        MARKETPLACE_INSTALL => Call::Install {
            assignment: assignment(payload)?,
            credentials: credentials()?,
        },
        MARKETPLACE_CONFIGURE => Call::Configure {
            credentials: credentials()?,
        },
        MARKETPLACE_ASSIGN => Call::Assign {
            assignment: assignment(payload)?,
        },
        MARKETPLACE_SET_ENABLED => Call::SetEnabled {
            enabled: flag(payload, "enabled")?,
        },
        MARKETPLACE_SET_TOOL => Call::SetTool {
            tool_name: text(payload, "toolName")?,
            enabled: flag(payload, "enabled")?,
        },
        MARKETPLACE_TEST => Call::Test,
        MARKETPLACE_UPDATE => Call::Update,
        MARKETPLACE_UNINSTALL => Call::Uninstall,
        _ => return None,
    };
    Some((item_id, call))
}

/// Whether Rust answers `payload`; anything else goes to Node.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    if tag == MARKETPLACE_SUBSCRIBE {
        return payload.is_object();
    }
    read(tag, payload).is_some()
}

/// The answer to one of the unary methods.
pub async fn answer(
    tag: &str,
    manager: &Arc<MarketplaceManager>,
    payload: &Value,
) -> Result<Value, Failure> {
    let (item_id, call) = read(tag, payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let manager = Arc::clone(manager);
    // An interrupted request must not leave the library without its record, so it has its own task.
    let answered = tokio::spawn(async move {
        match call {
            Call::Install {
                assignment,
                credentials,
            } => (manager.install(&item_id, assignment, &credentials)).await,
            Call::Configure { credentials } => manager.configure(&item_id, &credentials).await,
            Call::Assign { assignment } => manager.assign(&item_id, assignment).await,
            Call::SetEnabled { enabled } => manager.set_enabled(&item_id, enabled).await,
            Call::SetTool { tool_name, enabled } => {
                manager.set_tool(&item_id, &tool_name, enabled).await
            }
            Call::Test => manager.test(&item_id).await,
            Call::Update => manager.update(&item_id).await,
            Call::Uninstall => manager.uninstall(&item_id).await,
        }
    });
    match answered.await {
        Ok(answer) => answer.map_err(Failure::from),
        Err(join) => Err(Failure::Die(json!(join.to_string()))),
    }
}
