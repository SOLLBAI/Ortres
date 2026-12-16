//! `pullRequests.linkedThreads`, ported from `listLinkedPullRequestThreads` in
//! `apps/server/src/pullRequest/linkedThreads.ts`.
//!
//! Node keys a reference without a host or an `owner/repo` path through its
//! project, and compares keys after the source control registry rewrites
//! some hosts and spellings. Only keys every host leaves as written are
//! answered here; the rest go to Node.

use crate::linked_threads::{text, thread_json};
use crate::methods::is_untrimmed;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

/// Node's query, unchanged, so SQLite picks and orders the same rows.
const LINKED_THREADS_SQL: &str = r#"
  SELECT t.thread_id AS id, t.project_id AS "projectId", t.title,
    t.archived_at AS "archivedAt",
    (json_extract(t.payload_json, '$.settledAt') IS NOT NULL
      OR json_extract(t.payload_json, '$.settledOverride') IS 'settled') AS settled,
    json_extract(link.value, '$.host') AS host,
    json_extract(link.value, '$.repository') AS repository,
    json_extract(link.value, '$.number') AS number,
    json_extract(link.value, '$.url') AS url,
    t.updated_at AS "updatedAt"
  FROM orchestration_v2_projection_threads AS t
  JOIN json_each(t.payload_json, '$.pullRequests') AS link
  WHERE json_extract(link.value, '$.number') = ?1
    AND json_extract(link.value, '$.source') != 'stack-dismissed'
    AND t.deleted_at IS NULL
    AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1
  ORDER BY "updatedAt" DESC, id ASC
"#;

/// `Number.MAX_SAFE_INTEGER`, the bound of `PositiveInt`.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// A `PullRequestRef` Node would keep unchanged and key from itself alone.
pub fn is_valid_input(payload: &Value) -> bool {
    let Some(object) = payload.as_object() else {
        return false;
    };
    let kept = |value: &Value| {
        value
            .as_str()
            .is_some_and(|text| !text.is_empty() && is_untrimmed(text))
    };
    object.get("projectId").is_some_and(kept)
        && object.get("expectedAccountId").is_none_or(kept)
        && object.get("allowStale").is_none_or(Value::is_boolean)
        && input_key(payload).is_some()
}

fn number(payload: &Value) -> Option<i64> {
    payload
        .get("number")?
        .as_u64()
        .filter(|number| (1..=MAX_SAFE_INTEGER).contains(number))
        .and_then(|number| i64::try_from(number).ok())
}

/// `pullRequestSyncKey` for a reference naming its host and `owner/repo`.
fn input_key(payload: &Value) -> Option<(String, i64)> {
    let kept = |key: &str| {
        payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty() && is_untrimmed(text))
    };
    let repository = kept("repository").filter(|repository| repository.contains('/'))?;
    Some((canonical_key(kept("host")?, repository)?, number(payload)?))
}

/// `canonicalRepositoryKey` of a host and repository, when it is just their
/// lowercase spelling: no host the registry rewrites (Azure DevOps,
/// Bitbucket's SSH hosts, TanStack Source) and no path segment that
/// `canonicalRepositoryPath` would re-escape.
fn canonical_key(host: &str, repository: &str) -> Option<String> {
    if !host.is_ascii() || !repository.is_ascii() {
        return None;
    }
    let host = host.trim().to_ascii_lowercase();
    let repository = repository.trim().to_ascii_lowercase();
    let plain_host = !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !["azure", "visualstudio", "bitbucket", "tanstack"]
            .iter()
            .any(|name| host.contains(name));
    // What `encodeURIComponent` leaves unescaped.
    let plain_path = repository
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-_.!~*'()".contains(&b));
    (plain_host && plain_path).then(|| format!("{host}/{repository}"))
}

/// Whether a link's URL names `host` itself, so the authority a host may
/// read from it (Forgejo, Azure DevOps with a port) keys the link the same.
fn url_names_host(url: &str, host: &str) -> bool {
    if !url
        .bytes()
        .all(|b| b.is_ascii_graphic() && b != b'%' && b != b'\\')
    {
        return false;
    }
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    is_plain_hostname(authority) && authority.eq_ignore_ascii_case(host)
}

/// A hostname the URL parser keeps as written, lowercased: no port, user,
/// IPv4 form or punycode.
fn is_plain_hostname(name: &str) -> bool {
    let labels: Vec<&str> = name.split('.').collect();
    let ends_in_number = |label: &str| {
        label.bytes().all(|b| b.is_ascii_digit())
            || (label
                .get(..2)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("0x"))
                && label.bytes().skip(2).all(|b| b.is_ascii_hexdigit()))
    };
    labels.iter().all(|label| {
        !label.is_empty()
            && !label
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("xn--"))
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) && labels.last().is_some_and(|label| !ends_in_number(label))
}

/// The `PullRequestLinkedThreadsResult` for a payload `is_valid_input`
/// accepted. `None` hands the request to Node: a failed read, or a row Node
/// would fail on or might key differently.
pub fn answer(connection: &Connection, payload: &Value) -> Option<Value> {
    let (key, number) = input_key(payload)?;
    let mut statement = connection.prepare(LINKED_THREADS_SQL).ok()?;
    let rows = statement
        .query_map([number], |row| {
            (0..9)
                .map(|index| row.get::<_, Sql>(index))
                .collect::<Result<Vec<_>, _>>()
        })
        .ok()?;
    let mut threads = Vec::new();
    for row in rows {
        let row = row.ok()?;
        let [
            id,
            project_id,
            title,
            archived_at,
            settled,
            row_host,
            row_repository,
            row_number,
            row_url,
        ] = row.as_slice()
        else {
            return None;
        };
        // Node normalizes every row before comparing, failing on a missing host.
        let row_key = canonical_key(text(row_host)?, text(row_repository)?)?;
        let (host, _) = row_key.split_once('/')?;
        if !url_names_host(text(row_url)?, host) || *row_number != Sql::Integer(number) {
            return None;
        }
        if row_key == key {
            threads.push(thread_json(id, project_id, title, archived_at, settled)?);
        }
    }
    Some(json!({ "threads": threads }))
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (
                   thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
                   default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
                   active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                   archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL
                 );",
            )
            .expect("create thread table");
        connection
    }

    fn insert(
        connection: &Connection,
        thread_id: &str,
        updated_at: &str,
        archived_at: Option<&str>,
        deleted_at: Option<&str>,
        payload: Value,
    ) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_threads
                 (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
                  active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, payload_json)
                 VALUES (?1, 'p-1', 'Title ' || ?1, 'x', 'x', 'x', NULL, 'x', ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    thread_id,
                    updated_at,
                    archived_at,
                    deleted_at,
                    payload.to_string()
                ],
            )
            .expect("insert thread");
    }

    fn link(host: &str, repository: &str, number: u64) -> Value {
        json!({
            "host": host,
            "repository": repository,
            "number": number,
            "url": format!("https://{}/{repository}/pull/{number}", host.trim()),
            "source": "manual",
        })
    }

    fn input() -> Value {
        json!({ "projectId": "p-1", "host": "github.com", "repository": "owner/repo", "number": 42 })
    }

    #[test]
    fn validates_like_pull_request_ref_keyed_alone() {
        assert!(is_valid_input(&input()));
        let with = |key: &str, value: Value| {
            let mut payload = input();
            payload[key] = value;
            is_valid_input(&payload)
        };
        assert!(with("host", json!("GitHub.COM")));
        assert!(with("host", json!("gitlab.example.com")));
        assert!(with("repository", json!("Group/Sub/Repo.js")));
        assert!(with("allowStale", json!(true)));
        assert!(with("expectedAccountId", json!("acct")));
        assert!(with("number", json!(MAX_SAFE_INTEGER)));
        for (key, value) in [
            ("projectId", json!("")),
            ("projectId", json!(" p-1")),
            ("host", json!("")),
            ("host", json!(null)),
            ("host", json!("github.com ")),
            ("host", json!("gİthub.com")),
            ("host", json!("github.com:8443")),
            ("host", json!("dev.azure.com")),
            ("host", json!("ssh.bitbucket.org")),
            ("host", json!("source.tanstack.com")),
            ("repository", json!("repo")),
            ("repository", json!("owner/re po")),
            ("repository", json!("owner/re%20po")),
            ("repository", json!("owner/rÄpo")),
            ("number", json!(0)),
            ("number", json!(-1)),
            ("number", json!(1.5)),
            ("number", json!("42")),
            ("number", json!(MAX_SAFE_INTEGER + 1)),
            ("allowStale", json!(null)),
            ("expectedAccountId", json!("")),
        ] {
            assert!(!with(key, value.clone()), "{key} {value}");
        }
        let mut missing = input();
        missing
            .as_object_mut()
            .map(|payload| payload.remove("host"));
        assert!(!is_valid_input(&missing));
        assert!(!is_valid_input(&json!([])));
    }

    #[test]
    fn lists_matching_threads_most_recent_first() {
        let connection = connection();
        let pull_requests = |links: Vec<Value>| json!({ "pullRequests": links });
        insert(
            &connection,
            "t-old",
            "2026-01-01T00:00:00.000Z",
            None,
            None,
            pull_requests(vec![link(" GitHub.COM ", "Owner/Repo", 42)]),
        );
        insert(
            &connection,
            "t-new",
            "2026-02-01T00:00:00.000Z",
            Some("2026-02-02T00:00:00.000Z"),
            None,
            json!({ "pullRequests": [link("github.com", "owner/repo", 42)], "settledAt": "x" }),
        );
        insert(
            &connection,
            "t-same-b",
            "2026-01-15T00:00:00.000Z",
            None,
            None,
            json!({ "pullRequests": [link("github.com", "owner/repo", 42)], "settledOverride": "settled" }),
        );
        insert(
            &connection,
            "t-same-a",
            "2026-01-15T00:00:00.000Z",
            None,
            None,
            json!({ "pullRequests": [link("github.com", "owner/repo", 42)], "settledAt": null }),
        );
        insert(
            &connection,
            "t-deleted",
            "2026-03-01T00:00:00.000Z",
            None,
            Some("x"),
            pull_requests(vec![link("github.com", "owner/repo", 42)]),
        );
        insert(
            &connection,
            "t-side",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            json!({ "pullRequests": [link("github.com", "owner/repo", 42)], "lineage": { "sideChat": true } }),
        );
        let mut dismissed = link("github.com", "owner/repo", 42);
        dismissed["source"] = json!("stack-dismissed");
        let mut sourceless = link("github.com", "owner/repo", 42);
        sourceless.as_object_mut().map(|link| link.remove("source"));
        insert(
            &connection,
            "t-dismissed",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            pull_requests(vec![dismissed, sourceless]),
        );
        insert(
            &connection,
            "t-other",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            pull_requests(vec![
                link("github.com", "other/repo", 42),
                link("gitlab.com", "owner/repo", 42),
                link("github.com", "owner/repo", 43),
            ]),
        );
        insert(
            &connection,
            "t-none",
            "2026-03-01T00:00:00.000Z",
            None,
            None,
            json!({}),
        );
        assert_eq!(
            answer(&connection, &input()).map(|value| value.to_string()),
            Some(
                concat!(
                    r#"{"threads":["#,
                    r#"{"id":"t-new","projectId":"p-1","title":"Title t-new","archivedAt":"2026-02-02T00:00:00.000Z","settled":true},"#,
                    r#"{"id":"t-same-a","projectId":"p-1","title":"Title t-same-a","archivedAt":null,"settled":false},"#,
                    r#"{"id":"t-same-b","projectId":"p-1","title":"Title t-same-b","archivedAt":null,"settled":true},"#,
                    r#"{"id":"t-old","projectId":"p-1","title":"Title t-old","archivedAt":null,"settled":false}"#,
                    "]}"
                )
                .to_owned()
            )
        );
        let mut unknown = input();
        unknown["number"] = json!(7);
        assert_eq!(
            answer(&connection, &unknown),
            Some(json!({ "threads": [] }))
        );
    }

    #[test]
    fn hands_back_rows_node_might_key_differently() {
        let with_url = |url: &str| {
            let mut link = link("codeberg.org", "owner/repo", 42);
            link["url"] = json!(url);
            link
        };
        for (thread_id, link) in [
            (" t-1", link("github.com", "owner/repo", 42)),
            ("t-2", link("gİthub.com", "owner/repo", 42)),
            ("t-3", link("dev.azure.com", "org/project/_git/repo", 42)),
            ("t-4", link("github.com", "owner/re%20po", 42)),
            (
                "t-5",
                with_url("https://codeberg.org:3000/owner/repo/pulls/42"),
            ),
            ("t-6", with_url("https://other.org/owner/repo/pulls/42")),
            ("t-7", with_url("HTTPS://codeberg.org/owner/repo/pulls/42")),
            (
                "t-8",
                with_url("https://user@codeberg.org/owner/repo/pulls/42"),
            ),
            (
                "t-9",
                with_url("https://codeberg.org/owner/re%20po/pulls/42"),
            ),
            (
                "t-10",
                json!({ "repository": "owner/repo", "number": 42, "url": "https://github.com/owner/repo/pull/42", "source": "manual" }),
            ),
            (
                "t-11",
                json!({ "host": "github.com", "repository": "owner/repo", "number": 42.0, "url": "https://github.com/owner/repo/pull/42", "source": "manual" }),
            ),
        ] {
            let connection = connection();
            insert(
                &connection,
                thread_id,
                "x",
                None,
                None,
                json!({ "pullRequests": [link] }),
            );
            assert_eq!(answer(&connection, &input()), None, "{thread_id}");
        }
        let connection = connection();
        insert(
            &connection,
            " t-unmatched",
            "x",
            None,
            None,
            json!({ "pullRequests": [link("github.com", "other/repo", 42)] }),
        );
        insert(
            &connection,
            "t-forgejo",
            "x",
            None,
            None,
            json!({ "pullRequests": [with_url("https://Codeberg.org/owner/repo/pulls/42")] }),
        );
        assert_eq!(
            answer(&connection, &input()),
            Some(json!({ "threads": [] }))
        );
    }

    #[test]
    fn reads_plain_hostnames_only() {
        assert!(is_plain_hostname("github.com"));
        assert!(is_plain_hostname("git-lab.example.co"));
        for name in [
            "",
            "a..b",
            "github.com.",
            "127.0.0.1",
            "host.0x1f",
            "xn--bcher-kva.ch",
            "a:1",
        ] {
            assert!(!is_plain_hostname(name), "{name}");
        }
    }

    #[test]
    fn a_failed_read_hands_back() {
        let connection = connection();
        insert(&connection, "t-1", "x", None, None, json!({}));
        connection
            .execute(
                "UPDATE orchestration_v2_projection_threads SET payload_json = 'not json'",
                [],
            )
            .expect("break payload");
        assert_eq!(answer(&connection, &input()), None);
    }
}
