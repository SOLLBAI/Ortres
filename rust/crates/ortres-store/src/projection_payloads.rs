use rusqlite::{Connection, params};

/// The result of a read that first checks the thread exists.
#[derive(Debug, PartialEq, Eq)]
pub enum ThreadRead<T> {
    /// Node's `ProjectionStoreThreadNotFoundError`.
    NoThread,
    Found(T),
}

fn thread_exists(connection: &Connection, thread_id: &str) -> Result<bool, rusqlite::Error> {
    let mut stmt = connection.prepare(
        "SELECT thread_id FROM orchestration_v2_projection_threads WHERE thread_id = ? LIMIT 1",
    )?;
    let exists = stmt.exists(params![thread_id])?;
    Ok(exists)
}

fn read_single_payload(
    connection: &Connection,
    sql: &str,
    thread_id: &str,
    extra_id: &str,
    bind_extra_first: bool,
) -> Option<ThreadRead<Option<String>>> {
    let exists = match thread_exists(connection, thread_id) {
        Ok(v) => v,
        Err(_) => return None,
    };
    if !exists {
        return Some(ThreadRead::NoThread);
    }
    let mut stmt = match connection.prepare(sql) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let result: Result<Option<String>, rusqlite::Error> = if bind_extra_first {
        stmt.query_row(params![extra_id, thread_id], |row| row.get::<_, String>(0))
            .map(Some)
    } else {
        stmt.query_row(params![thread_id, extra_id], |row| row.get::<_, String>(0))
            .map(Some)
    };
    match result {
        Ok(payload) => Some(ThreadRead::Found(payload)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(ThreadRead::Found(None)),
        Err(_) => None,
    }
}

pub fn plan(
    connection: &Connection,
    thread_id: &str,
    plan_id: &str,
) -> Option<ThreadRead<Option<String>>> {
    read_single_payload(
        connection,
        "SELECT payload_json FROM orchestration_v2_projection_plans WHERE thread_id = ? AND plan_id = ?",
        thread_id,
        plan_id,
        false,
    )
}

pub fn runtime_request(
    connection: &Connection,
    thread_id: &str,
    request_id: &str,
) -> Option<ThreadRead<Option<String>>> {
    read_single_payload(
        connection,
        "SELECT payload_json FROM orchestration_v2_projection_runtime_requests WHERE thread_id = ? AND runtime_request_id = ?",
        thread_id,
        request_id,
        false,
    )
}

pub fn run_message(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
) -> Option<ThreadRead<Option<String>>> {
    let exists = match thread_exists(connection, thread_id) {
        Ok(v) => v,
        Err(_) => return None,
    };
    if !exists {
        return Some(ThreadRead::NoThread);
    }
    let mut stmt = match connection.prepare(
        "SELECT message.payload_json FROM orchestration_v2_projection_messages AS message JOIN orchestration_v2_projection_runs AS run ON message.message_id = json_extract(run.payload_json, '$.userMessageId') WHERE run.thread_id = ? AND run.run_id = ? AND message.thread_id = ?",
    ) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let result: Result<Option<String>, rusqlite::Error> = stmt
        .query_row(params![thread_id, run_id, thread_id], |row| {
            row.get::<_, String>(0)
        })
        .map(Some);
    match result {
        Ok(payload) => Some(ThreadRead::Found(payload)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(ThreadRead::Found(None)),
        Err(_) => None,
    }
}

pub fn run(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
) -> Option<ThreadRead<Option<String>>> {
    read_single_payload(
        connection,
        "SELECT payload_json FROM orchestration_v2_projection_runs WHERE run_id = ? AND thread_id = ?",
        thread_id,
        run_id,
        true,
    )
}

pub fn held_queued_runs(connection: &Connection, thread_id: &str) -> Option<Vec<String>> {
    let mut stmt = match connection.prepare(
        "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id = ? AND status = 'queued' AND json_extract(payload_json, '$.queueHeld') IS 1 ORDER BY ordinal ASC",
    ) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let rows = match stmt.query_map(params![thread_id], |row| row.get::<_, String>(0)) {
        Ok(r) => r,
        Err(_) => return None,
    };
    let mut out = Vec::new();
    for item in rows {
        match item {
            Ok(payload) => out.push(payload),
            Err(_) => return None,
        }
    }
    Some(out)
}

pub fn messages_by_id(
    connection: &Connection,
    thread_id: &str,
    message_ids: &[String],
) -> Option<Vec<String>> {
    if message_ids.is_empty() {
        return Some(Vec::new());
    }
    // de-duplicate keeping first occurrence
    let mut seen = std::collections::HashSet::new();
    let mut deduped = Vec::new();
    for id in message_ids {
        if seen.insert(id.clone()) {
            deduped.push(id.clone());
        }
    }
    let id_json = match serde_json::to_string(&deduped) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let mut stmt = match connection.prepare(
        "SELECT message.payload_json FROM json_each(?) AS requested CROSS JOIN orchestration_v2_projection_messages AS message ON message.message_id = requested.value WHERE message.thread_id = ?",
    ) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let rows = match stmt.query_map(params![id_json, thread_id], |row| row.get::<_, String>(0)) {
        Ok(r) => r,
        Err(_) => return None,
    };
    let mut out = Vec::new();
    for item in rows {
        match item {
            Ok(payload) => out.push(payload),
            Err(_) => return None,
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory");
        conn.execute_batch(
            "
CREATE TABLE orchestration_v2_projection_threads (
  thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
  default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
  active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_plans (
  plan_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT NOT NULL, kind TEXT NOT NULL,
  status TEXT NOT NULL, payload_json TEXT NOT NULL);
CREATE TABLE orchestration_v2_projection_runtime_requests (
  runtime_request_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, node_id TEXT NOT NULL, provider_turn_id TEXT,
  kind TEXT NOT NULL, status TEXT NOT NULL, created_at TEXT NOT NULL, resolved_at TEXT, payload_json TEXT NOT NULL);
CREATE TABLE orchestration_v2_projection_runs (
  run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL,
  provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT,
  payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_messages (
  message_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT, role TEXT NOT NULL,
  streaming INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL,
  search_text TEXT);
",
        )
        .expect("create tables");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, payload_json) VALUES (?1,'p','t','x','x','x','x','x','{}')",
            params!["t1"],
        )
        .expect("t1");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, payload_json) VALUES (?1,'p','t','x','x','x','x','x','{}')",
            params!["t2"],
        )
        .expect("t2");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_plans (plan_id, thread_id, node_id, kind, status, payload_json) VALUES ('pl1','t1','n','proposed_plan','active','{\"id\":\"pl1\"}')",
            [],
        )
        .expect("pl1");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests (runtime_request_id, thread_id, node_id, kind, status, created_at, payload_json) VALUES ('rq1','t1','n','approval','pending','x','{\"id\":\"rq1\"}')",
            [],
        )
        .expect("rq1");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r1','t1',1,'x','completed','x','{\"id\":\"r1\",\"userMessageId\":\"m1\"}')",
            [],
        )
        .expect("r1");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r3','t1',3,'x','queued','x','{\"id\":\"r3\",\"queueHeld\":true}')",
            [],
        )
        .expect("r3");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r2','t1',2,'x','queued','x','{\"id\":\"r2\",\"queueHeld\":true}')",
            [],
        )
        .expect("r2");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r4','t1',4,'x','queued','x','{\"id\":\"r4\"}')",
            [],
        )
        .expect("r4");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r5','t2',1,'x','completed','x','{\"id\":\"r5\",\"userMessageId\":\"m9\"}')",
            [],
        )
        .expect("r5");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, role, streaming, created_at, updated_at, payload_json) VALUES ('m1','t1','user',0,'x','x','{\"id\":\"m1\"}')",
            [],
        )
        .expect("m1");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, role, streaming, created_at, updated_at, payload_json) VALUES ('m2','t1','assistant',0,'x','x','{\"id\":\"m2\"}')",
            [],
        )
        .expect("m2");
        conn.execute(
            "INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, role, streaming, created_at, updated_at, payload_json) VALUES ('m9','t1','user',0,'x','x','{\"id\":\"m9\"}')",
            [],
        )
        .expect("m9");
        conn
    }

    #[test]
    fn plan_checks() {
        let conn = setup();
        assert_eq!(
            plan(&conn, "t1", "pl1"),
            Some(ThreadRead::Found(Some("{\"id\":\"pl1\"}".to_owned())))
        );
        assert_eq!(plan(&conn, "t1", "nope"), Some(ThreadRead::Found(None)));
        assert_eq!(plan(&conn, "ghost", "pl1"), Some(ThreadRead::NoThread));
    }

    #[test]
    fn runtime_request_checks() {
        let conn = setup();
        assert_eq!(
            runtime_request(&conn, "t1", "rq1"),
            Some(ThreadRead::Found(Some("{\"id\":\"rq1\"}".to_owned())))
        );
        assert_eq!(
            runtime_request(&conn, "t2", "rq1"),
            Some(ThreadRead::Found(None))
        );
    }

    #[test]
    fn run_message_checks() {
        let conn = setup();
        assert_eq!(
            run_message(&conn, "t1", "r1"),
            Some(ThreadRead::Found(Some("{\"id\":\"m1\"}".to_owned())))
        );
        assert_eq!(
            run_message(&conn, "t2", "r5"),
            Some(ThreadRead::Found(None))
        );
    }

    #[test]
    fn run_checks() {
        let conn = setup();
        assert_eq!(
            run(&conn, "t1", "r2"),
            Some(ThreadRead::Found(Some(
                "{\"id\":\"r2\",\"queueHeld\":true}".to_owned()
            )))
        );
        assert_eq!(run(&conn, "t2", "r2"), Some(ThreadRead::Found(None)));
        assert_eq!(run(&conn, "ghost", "r2"), Some(ThreadRead::NoThread));
    }

    #[test]
    fn held_queued_runs_checks() {
        let conn = setup();
        assert_eq!(
            held_queued_runs(&conn, "t1"),
            Some(vec![
                "{\"id\":\"r2\",\"queueHeld\":true}".to_owned(),
                "{\"id\":\"r3\",\"queueHeld\":true}".to_owned()
            ])
        );
        assert_eq!(held_queued_runs(&conn, "t2"), Some(vec![]));
    }

    #[test]
    fn messages_by_id_checks() {
        let conn = setup();
        let ids = vec![
            "m2".to_owned(),
            "m1".to_owned(),
            "m2".to_owned(),
            "zz".to_owned(),
        ];
        let mut got = messages_by_id(&conn, "t1", &ids).expect("some");
        got.sort();
        assert_eq!(got, vec!["{\"id\":\"m1\"}", "{\"id\":\"m2\"}"]);
        assert_eq!(
            messages_by_id(&conn, "t1", &[]),
            Some(vec![] as Vec<String>)
        );
        // must not touch db: drop table then call with []
        let conn2 = setup();
        conn2
            .execute_batch("DROP TABLE orchestration_v2_projection_messages;")
            .expect("drop");
        assert_eq!(
            messages_by_id(&conn2, "t1", &[]),
            Some(vec![] as Vec<String>)
        );
    }

    #[test]
    fn error_returns_none() {
        let conn = setup();
        conn.execute_batch("DROP TABLE orchestration_v2_projection_plans;")
            .expect("drop");
        assert_eq!(plan(&conn, "t1", "pl1"), None);
    }
}
