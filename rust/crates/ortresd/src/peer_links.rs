//! `peerLinks.names`, ported from `names` and `toLink` in
//! `apps/server/src/peer/PeerLinks.ts`. Node fails the whole call when any row
//! does not decode, so any row this port is unsure of hands the call to Node.

use crate::methods::is_untrimmed;
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use serde_json::{Map, Value};

/// `AuthMcpClientAccess` in packages/contracts/src/auth.ts.
const ACCESS: &[&str] = &[
    "read-only",
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];

/// The `{ links }` result: links that expire after `now_millis`, by label then id.
pub fn names(connection: &Connection, now_millis: i64) -> Option<Value> {
    let mut statement = connection
        .prepare_cached(
            "SELECT environment_id, label, urls_json, access, linked_at, expires_at,
                    last_reached_at, fenced
             FROM peer_environment_links ORDER BY label, environment_id",
        )
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut links = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let text = |index: usize| match row.get_ref(index).ok()? {
            ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
            _ => None,
        };
        let environment_id = text(0).filter(|id| !id.is_empty() && is_untrimmed(id))?;
        let label = text(1)?;
        serde_json::from_str::<Vec<String>>(&text(2)?).ok()?;
        if !ACCESS.contains(&text(3)?.as_str()) {
            return None;
        }
        let linked_at = crate::iso::parse(&text(4)?)?;
        // Node reads every stored date, and a date it cannot read fails the call.
        match row.get_ref(6).ok()? {
            ValueRef::Null => {}
            ValueRef::Text(bytes) => {
                crate::iso::parse(std::str::from_utf8(bytes).ok()?)?;
            }
            _ => return None,
        }
        // `row.fenced === 1`: a link stored before fencing counts as expired.
        let fenced = match row.get_ref(7).ok()? {
            ValueRef::Integer(value) => value == 1,
            ValueRef::Real(value) => value == 1.0,
            _ => false,
        };
        let expires_at = if fenced {
            crate::iso::parse(&text(5)?)?
        } else {
            linked_at
        };
        if expires_at > now_millis {
            let mut link = Map::new();
            link.insert("environmentId".into(), Value::String(environment_id));
            link.insert("label".into(), Value::String(label));
            links.push(Value::Object(link));
        }
    }
    let mut result = Map::new();
    result.insert("links".into(), Value::Array(links));
    Some(Value::Object(result))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const NOW: i64 = 1_765_800_000_000;

    fn database() -> Connection {
        let connection = Connection::open_in_memory().expect("memory");
        connection
            .execute_batch(
                "CREATE TABLE peer_environment_links (
                    environment_id TEXT PRIMARY KEY, secret_name TEXT NOT NULL,
                    label TEXT NOT NULL, urls_json TEXT NOT NULL, access TEXT NOT NULL,
                    linked_at TEXT NOT NULL, expires_at TEXT NOT NULL, last_reached_at TEXT,
                    last_error TEXT, fenced INTEGER NOT NULL DEFAULT 0)",
            )
            .expect("table");
        connection
    }

    fn insert(connection: &Connection, id: &str, label: &str, expires_at: &str, fenced: i64) {
        connection
            .execute(
                "INSERT INTO peer_environment_links VALUES
                 (?1, 's', ?2, '[\"https://a\"]', 'read-only', '2025-01-01T00:00:00.000Z', ?3,
                  NULL, NULL, ?4)",
                rusqlite::params![id, label, expires_at, fenced],
            )
            .expect("insert");
    }

    #[test]
    fn lists_unexpired_fenced_links_by_label() {
        let connection = database();
        insert(&connection, "env-b", "Same", "2026-01-01T00:00:00.000Z", 1);
        insert(&connection, "env-a", "Same", "2026-01-01T00:00:00.000Z", 1);
        insert(&connection, "env-c", "Alpha", "2026-01-01T00:00:00.000Z", 1);
        insert(&connection, "env-old", "Old", "2025-06-01T00:00:00.000Z", 1);
        insert(
            &connection,
            "env-unfenced",
            "Unfenced",
            "2026-01-01T00:00:00.000Z",
            0,
        );
        assert_eq!(
            names(&connection, NOW),
            Some(json!({ "links": [
                { "environmentId": "env-c", "label": "Alpha" },
                { "environmentId": "env-a", "label": "Same" },
                { "environmentId": "env-b", "label": "Same" },
            ] }))
        );
    }

    #[test]
    fn hands_back_rows_node_cannot_read() {
        let connection = database();
        insert(&connection, "env", "Label", "soon", 1);
        assert_eq!(names(&connection, NOW), None);
        let connection = database();
        insert(&connection, "env", "Label", "2026-01-01T00:00:00.000Z", 1);
        connection
            .execute("UPDATE peer_environment_links SET urls_json = 'nope'", [])
            .expect("update");
        assert_eq!(names(&connection, NOW), None);
    }
}
