/** The copy of the database: how it is taken, what is taken out of it, and what it holds. */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";
import * as NodeURL from "node:url";

import { Refusal } from "./folders.mjs";

const stamp = (file) => {
  const stat = NodeFS.statSync(file, { bigint: true, throwIfNoEntry: false });
  return stat === undefined ? "" : `${stat.size}:${stat.mtimeNs}`;
};

/**
 * Copies a database that may be in use with SQLite's online backup, over a connection that cannot
 * write. SQLite makes side files even to read a database nobody has open, so one without them is
 * read as a file that does not change, and the copy only counts if that was true.
 */
export async function backupDatabase(file, copy) {
  const [log, index] = ["-wal", "-shm"].map((suffix) => NodeFS.existsSync(file + suffix));
  if (log && !index) {
    throw new Refusal("the source was not closed properly; start and stop the usual server on it");
  }
  const url = NodeURL.pathToFileURL(file);
  if (!log) url.searchParams.set("immutable", "1");
  const before = stamp(file);
  const source = new NodeSqlite.DatabaseSync(url, { readOnly: true, timeout: 10_000 });
  try {
    await NodeSqlite.backup(source, copy, { rate: 2000 });
  } finally {
    source.close();
  }
  if (!log && (stamp(file) !== before || NodeFS.existsSync(`${file}-wal`))) {
    throw new Refusal("a server started on the source meanwhile; try again");
  }
  const copied = new NodeSqlite.DatabaseSync(copy, { readOnly: true });
  try {
    if (copied.prepare("PRAGMA quick_check(1)").get().quick_check !== "ok") {
      throw new Refusal("the copy of the database is damaged, and so may the source be");
    }
  } finally {
    copied.close();
  }
}

const tablesOf = (database) =>
  new Set(
    database
      .prepare("SELECT name FROM sqlite_schema WHERE type = 'table'")
      .all()
      .map(({ name }) => name),
  );

const columnsOf = (database, table) =>
  database
    .prepare("SELECT name FROM pragma_table_info(?)")
    .all(table)
    .map(({ name }) => name);

/** What the source holds that a client can read: ids, and nothing a person wrote. */
export function inventory(file) {
  const database = new NodeSqlite.DatabaseSync(file, { readOnly: true });
  try {
    const tables = tablesOf(database);
    const ids = (table, sql) =>
      tables.has(table)
        ? database
            .prepare(sql)
            .all()
            .map(({ id }) => id)
        : [];
    const threads = ids(
      "orchestration_v2_projection_threads",
      `SELECT thread_id AS id FROM orchestration_v2_projection_threads
       WHERE deleted_at IS NULL ORDER BY thread_id`,
    );
    const messages = new Map(threads.map((id) => [id, []]));
    const stored = database.prepare(
      "SELECT thread_id AS thread, message_id AS id FROM orchestration_v2_projection_messages",
    );
    for (const { thread, id } of stored.iterate()) messages.get(thread)?.push(id);
    return {
      head: database.prepare("SELECT MAX(migration_id) AS head FROM effect_sql_migrations").get()
        .head,
      projects: ids(
        "projection_projects",
        "SELECT project_id AS id FROM projection_projects WHERE deleted_at IS NULL",
      ),
      threads,
      messages,
      tasks: tables.has("agent_tasks")
        ? database.prepare("SELECT task_id AS id, project_id AS project FROM agent_tasks").all()
        : [],
      schedules: ids("scheduled_tasks", "SELECT task_id AS id FROM scheduled_tasks"),
      /** Recovery changes these, each server at its own time. */
      unfinished: ids(
        "orchestration_v2_projection_runs",
        `SELECT DISTINCT thread_id AS id FROM orchestration_v2_projection_runs
         WHERE status IN ('preparing', 'queued', 'starting', 'running', 'waiting')
         UNION SELECT thread_id FROM orchestration_v2_effect_outbox
         WHERE status IN ('pending', 'running')`,
      ),
      /** Threads of the first version of Ortres whose messages a start of Node still brings over. */
      waitingForImport: ids(
        "orchestration_v2_legacy_imports",
        `SELECT thread_id AS id FROM orchestration_v2_legacy_imports
         WHERE transcript_imported_at IS NULL`,
      ),
    };
  } finally {
    database.close();
  }
}

/** The tables that tell a server in which folders to work. */
const WITH_FOLDERS = [
  "projection_projects",
  "orchestration_v2_projection_threads",
  "orchestration_v2_projection_checkpoint_scopes",
  "orchestration_v2_projection_provider_sessions",
  "orchestration_v2_projection_provider_threads",
  "orchestration_v2_thread_launch_workflows",
  "agent_team_workspaces",
  "task_folders",
];
const FOLDER_KEY = /(?:path|root|cwd|dir|directory|folder|checkout)s?(?:_json)?$/i;
const isAbsolute = (text) => NodePath.win32.isAbsolute(text) || NodePath.posix.isAbsolute(text);

/** Gives every folder that a server would work in a name under `nowhere`, where nothing is. */
function leadNowhere(database, nowhere) {
  const names = new Map();
  const rename = (path) => {
    if (!names.has(path)) names.set(path, NodePath.join(nowhere, String(names.size + 1)));
    return names.get(path);
  };
  const walk = (value, key) => {
    if (typeof value === "string") {
      return FOLDER_KEY.test(key) && isAbsolute(value) ? rename(value) : value;
    }
    if (Array.isArray(value)) return value.map((item) => walk(item, key));
    if (value === null || typeof value !== "object") return value;
    return Object.fromEntries(
      Object.entries(value).map(([name, child]) => [name, walk(child, name)]),
    );
  };
  const inColumn = (value, column) => {
    if (typeof value !== "string") return value;
    if (!/^\s*[[{]/.test(value)) return walk(value, column);
    let parsed;
    try {
      parsed = JSON.parse(value);
    } catch {
      return value;
    }
    const before = JSON.stringify(parsed);
    const after = JSON.stringify(walk(parsed, column));
    return after === before ? value : after;
  };
  const tables = tablesOf(database);
  for (const table of WITH_FOLDERS.filter((name) => tables.has(name))) {
    const columns = columnsOf(database, table);
    const rows = database.prepare(`SELECT rowid AS row_number, * FROM ${table}`).all();
    for (const { row_number: rowNumber, ...row } of rows) {
      for (const column of columns) {
        const changed = inColumn(row[column], column);
        if (changed === row[column]) continue;
        database
          .prepare(`UPDATE ${table} SET "${column}" = ? WHERE rowid = ?`)
          .run(changed, rowNumber);
      }
    }
  }
  return names.size;
}

/** What must find nothing in a copy that a server may be started on. */
const CAN_ACT = {
  schedules: ["scheduled_tasks", "enabled <> 0 OR next_run_at IS NOT NULL"],
  webhooks: ["scheduled_task_webhook_pending", "1"],
  effects: ["orchestration_v2_effect_outbox", "status IN ('pending', 'running')"],
  peerLinks: ["peer_environment_links", "1"],
  sessions: ["auth_sessions", "1"],
  pairingLinks: ["auth_pairing_links", "1"],
  connectDevices: ["auth_connect_devices", "1"],
  usageLimitResumes: [
    "orchestration_v2_projection_threads",
    "json_extract(payload_json, '$.limitRecovery') IS NOT NULL",
  ],
};

/**
 * Takes out of the copy all that makes a server act by itself. Rows that the trial counts stay.
 * Answers how many of each were held back.
 */
export function holdBack(file, nowhere) {
  const database = new NodeSqlite.DatabaseSync(file, { enableForeignKeyConstraints: false });
  try {
    const tables = tablesOf(database);
    const count = () =>
      Object.fromEntries(
        Object.entries(CAN_ACT)
          .filter(([, [table]]) => tables.has(table))
          .map(([name, [table, condition]]) => [
            name,
            database.prepare(`SELECT count(*) AS count FROM ${table} WHERE ${condition}`).get()
              .count,
          ]),
      );
    const held = count();
    const change = (table, sql) => {
      if (tables.has(table)) database.exec(sql);
    };
    // What a deleted secret leaves in the file would else stay readable.
    database.exec("PRAGMA secure_delete = ON; BEGIN");
    change("scheduled_tasks", "UPDATE scheduled_tasks SET enabled = 0, next_run_at = NULL");
    for (const column of ["webhook_token", "webhook_secret"]) {
      if (
        tables.has("scheduled_tasks") &&
        columnsOf(database, "scheduled_tasks").includes(column)
      ) {
        database.exec(
          `UPDATE scheduled_tasks SET ${column} = lower(hex(randomblob(32))) WHERE ${column} IS NOT NULL`,
        );
      }
    }
    for (const table of [
      "scheduled_task_webhook_pending",
      "peer_environment_links",
      "auth_sessions",
      "auth_pairing_links",
      "auth_connect_devices",
    ]) {
      change(table, `DELETE FROM ${table}`);
    }
    change(
      "orchestration_v2_effect_outbox",
      `UPDATE orchestration_v2_effect_outbox
       SET status = 'failed', lease_owner = NULL, lease_expires_at = NULL,
         completed_at = updated_at, last_error = 'Held back in a trial'
       WHERE status IN ('pending', 'running')`,
    );
    change(
      "orchestration_v2_projection_threads",
      `UPDATE orchestration_v2_projection_threads
       SET payload_json = json_remove(payload_json, '$.limitRecovery')
       WHERE json_extract(payload_json, '$.limitRecovery') IS NOT NULL`,
    );
    if (columnsOf(database, "projection_projects").includes("auto_pull")) {
      database.exec("UPDATE projection_projects SET auto_pull = 0");
    }
    const folders = leadNowhere(database, nowhere);
    database.exec("COMMIT");
    const left = Object.entries(count()).filter(([, number]) => number > 0);
    if (left.length > 0) {
      throw new Refusal(`the copy could still act: ${left.map(([name]) => name).join(", ")}`);
    }
    // The file alone is copied for each server.
    database.exec("PRAGMA wal_checkpoint(TRUNCATE)");
    return { ...held, folders };
  } finally {
    database.close();
  }
}

/** What the servers did in the copy by themselves, and whether a real folder came back into it. */
export function afterwards(file, nowhere, since) {
  const database = new NodeSqlite.DatabaseSync(file, { readOnly: true, timeout: 5000 });
  try {
    const from = new Date(since).toISOString();
    const effects = database
      .prepare(
        `SELECT effect_type AS type, count(*) AS count FROM orchestration_v2_effect_outbox
         WHERE created_at >= ? GROUP BY effect_type`,
      )
      .all(from);
    const real = database
      .prepare(
        `SELECT count(*) AS count FROM (
           SELECT workspace_root AS path FROM projection_projects
           UNION ALL SELECT json_extract(payload_json, '$.worktreePath')
           FROM orchestration_v2_projection_threads
         ) WHERE path IS NOT NULL AND substr(path, 1, ?) <> ?`,
      )
      .get(nowhere.length, nowhere);
    return {
      effects: Object.fromEntries(effects.map(({ type, count }) => [type, count])),
      realFolders: real.count,
    };
  } finally {
    database.close();
  }
}
