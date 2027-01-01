//! Which environments this device trusts to answer for each other's pull requests, from
//! `connection/pullRequestRoutingPermissions.ts`. Trust belongs to the saved addresses: with
//! another or a changed one it is gone.

use std::collections::HashMap;

use gpui_kit::*;
use serde_json::{Value, json};

use super::{Live, PreferencesError};
use crate::data::{LOCAL_ENVIRONMENT, RoutingPermission};

const PREFERENCE: &str = "pullRequestRoutingPermissions";

fn word(permission: RoutingPermission) -> &'static str {
    match permission {
        RoutingPermission::Read => "read",
        RoutingPermission::ReadWrite => "read-write",
    }
}

impl Live {
    /// Every address of a connection, whatever their order.
    fn connection_key(&self, key: &str) -> Option<String> {
        let mut addresses: Vec<&str> = if key == LOCAL_ENVIRONMENT {
            vec![self.web_base_url.as_deref()?]
        } else {
            let saved = self.saved.list.iter().find(|it| it.id == key)?;
            if let Some(ssh) = &saved.ssh {
                // Its address is another one with each start.
                return Some(format!("ssh://{}", ssh.display()));
            }
            saved.addresses().collect()
        };
        addresses.sort_unstable();
        serde_json::to_string(&addresses).ok()
    }

    fn stored_routing(&self) -> Vec<Value> {
        let stored = self.preferences.values().get(PREFERENCE);
        stored
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// `None` is off.
    pub fn routing_permission(&self, key: &str) -> Option<RoutingPermission> {
        let connection = self.connection_key(key)?;
        let stored = self.stored_routing();
        let found = stored
            .iter()
            .find(|it| it["environmentId"] == key && it["connectionKey"] == connection.as_str())?;
        [RoutingPermission::Read, RoutingPermission::ReadWrite]
            .into_iter()
            .find(|it| found["permission"] == word(*it))
    }

    /// Hands the data what is trusted now.
    pub(super) fn apply_routing(&self) {
        let Some(data) = &self.data else {
            return;
        };
        let saved = self.saved.list.iter().map(|it| it.id.as_str());
        let permissions: HashMap<String, RoutingPermission> = std::iter::once(LOCAL_ENVIRONMENT)
            .chain(saved)
            .filter_map(|key| Some((key.to_owned(), self.routing_permission(key)?)))
            .collect();
        data.set_routing(permissions);
    }

    /// Keeps the choice for a connection; `None` forgets it.
    pub(super) fn keep_routing(
        &mut self,
        key: &str,
        permission: Option<RoutingPermission>,
    ) -> Result<(), PreferencesError> {
        let mut stored = self.stored_routing();
        let held = stored.len();
        stored.retain(|it| it["environmentId"] != key);
        let added = permission.zip(self.connection_key(key));
        if added.is_none() && stored.len() == held {
            return Ok(());
        }
        if let Some((permission, connection)) = added {
            stored.push(json!({
                "environmentId": key,
                "connectionKey": connection,
                "permission": word(permission),
            }));
        }
        let kept = self.preferences.set(&[(PREFERENCE, stored.into())]);
        self.apply_routing();
        kept
    }
}

pub fn set_routing_permission(
    cx: &mut App,
    key: &str,
    permission: Option<RoutingPermission>,
) -> Result<(), PreferencesError> {
    if !cx.has_global::<Live>() {
        cx.set_global(Live::offline());
    }
    cx.update_global::<Live, _>(|live, _| live.keep_routing(key, permission))
}
