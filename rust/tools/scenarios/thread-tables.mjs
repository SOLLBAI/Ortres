import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

/** The tables whose one writer is the orchestrator, each with the column that says whose row it is. */
const TABLES = {
  orchestration_events: "stream_id",
  orchestration_command_receipts: "aggregate_id",
  orchestration_v2_effect_outbox: "thread_id",
  orchestration_v2_projection_checkpoint_scopes: "thread_id",
  orchestration_v2_projection_checkpoints: "thread_id",
  orchestration_v2_projection_context_handoffs: "thread_id",
  orchestration_v2_projection_context_transfers: "target_thread_id",
  orchestration_v2_projection_messages: "thread_id",
  orchestration_v2_projection_nodes: "thread_id",
  orchestration_v2_projection_plans: "thread_id",
  orchestration_v2_projection_provider_session_bindings: "thread_id",
  orchestration_v2_projection_provider_sessions: "thread_id",
  orchestration_v2_projection_provider_threads: "thread_id",
  orchestration_v2_projection_provider_turns: "thread_id",
  orchestration_v2_projection_run_attempts: "thread_id",
  orchestration_v2_projection_runs: "thread_id",
  orchestration_v2_projection_runtime_requests: "thread_id",
  orchestration_v2_projection_subagents: "thread_id",
  orchestration_v2_projection_thread_item_counts: "thread_id",
  orchestration_v2_projection_threads: "thread_id",
  orchestration_v2_projection_turn_item_counts: "thread_id",
  orchestration_v2_projection_turn_items: "thread_id",
  orchestration_v2_thread_launch_workflows: "thread_id",
  orchestration_v2_turn_item_positions: "thread_id",
  projection_projects: "project_id",
};

function withDatabase(home, read) {
  const path = NodePath.join(home, "userdata", "statev2.sqlite");
  const database = new NodeSqlite.DatabaseSync(path, { readOnly: true, timeout: 5000 });
  try {
    // All reads see one state, though the server goes on writing.
    database.exec("BEGIN");
    return read(database);
  } finally {
    database.close();
  }
}

/** The threads that are not deleted, each with whether it has a run that is not over. */
export function storedThreads(home) {
  return withDatabase(home, (database) =>
    database
      .prepare(
        `SELECT thread_id AS id, EXISTS (
           SELECT 1 FROM orchestration_v2_projection_runs AS runs
           WHERE runs.thread_id = threads.thread_id
             AND status IN ('preparing', 'queued', 'starting', 'running', 'waiting')
         ) AS busy
         FROM orchestration_v2_projection_threads AS threads
         WHERE deleted_at IS NULL ORDER BY thread_id`,
      )
      .all()
      .map(({ id, busy }) => ({ id, busy: busy === 1 })),
  );
}

/** Whether no turn of the threads is under way. A queued one may wait for the user. */
export function isStopped(home, threadIds) {
  return withDatabase(home, (database) => {
    const active = database.prepare(
      `SELECT count(*) AS count FROM orchestration_v2_projection_runs
       WHERE status IN ('preparing', 'starting', 'running', 'waiting')
         AND thread_id IN (${threadIds.map(() => "?").join()})`,
    );
    return active.get(...threadIds).count === 0;
  });
}

/** What the worker has not done yet, of every thread. */
export function unfinishedEffects(home) {
  return withDatabase(home, (database) =>
    database
      .prepare(
        `SELECT thread_id, effect_type, status, attempt_count, updated_at, last_error
         FROM orchestration_v2_effect_outbox WHERE status IN ('pending', 'running')
         ORDER BY created_at`,
      )
      .all()
      .map((row) => JSON.stringify(row)),
  );
}

/** What the threads of an `ortresd --without-node` could not do from `since` on, for want of Node. */
export function threadRefusals(home, since) {
  if (!NodeFS.existsSync(NodePath.join(home, "userdata", "statev2.sqlite"))) return [];
  return withDatabase(home, (database) => {
    const exists = database.prepare("SELECT 1 FROM sqlite_master WHERE name = ?");
    if (exists.get("orchestration_v2_effect_outbox") === undefined) return [];
    const from = new Date(since).toISOString();
    const texts = [
      ...database
        .prepare("SELECT payload_json AS text FROM orchestration_events WHERE occurred_at >= ?")
        .all(from),
      ...database
        .prepare(
          "SELECT last_error AS text FROM orchestration_v2_effect_outbox WHERE updated_at >= ?",
        )
        .all(from),
    ];
    const refusal =
      /[^"\\]*(?:without Node|not registered in this build|provider instance is unavailable)[^"\\]*/g;
    return [...new Set(texts.flatMap(({ text }) => text?.match(refusal) ?? []))];
  });
}

/** Whether the worker has nothing left to do for the threads. */
export function isQuiet(home, threadIds) {
  return withDatabase(home, (database) => {
    const holes = threadIds.map(() => "?").join();
    const waiting = database.prepare(
      `SELECT count(*) AS count FROM orchestration_v2_effect_outbox
       WHERE status IN ('pending', 'running') AND thread_id IN (${holes})`,
    );
    return waiting.get(...threadIds).count === 0;
  });
}

const parsed = (value) => {
  if (typeof value !== "string" || !/^[[{]/.test(value)) return value;
  try {
    return JSON.parse(value);
  } catch {
    return value;
  }
};

/** The stored workflow values, parsed, in key order. */
export function workflowStore(home) {
  return withDatabase(home, (database) =>
    database
      .prepare("SELECT key, value_json FROM workflow_store ORDER BY key")
      .all()
      .map(({ key, value_json: value }) => ({ key, value: parsed(value) })),
  );
}

/** The rows of the threads and projects `owners`, as `{ kind, value }`, events in their order. */
export function readRows(home, owners) {
  const rows = withDatabase(home, (database) =>
    Object.entries(TABLES).flatMap(([kind, owner]) => {
      const holes = owners.map(() => "?").join();
      const order = kind === "orchestration_events" ? "ORDER BY sequence" : "";
      const rows = database
        .prepare(`SELECT * FROM ${kind} WHERE ${owner} IN (${holes}) ${order}`)
        .all(...owners)
        .map((row) =>
          Object.fromEntries(Object.entries(row).map(([key, value]) => [key, parsed(value)])),
        );
      if (kind !== "orchestration_events") return rows.map((value) => ({ kind, value }));
      const events = rows.map(({ event_type: type, payload_json: payload, ...row }) => ({
        entity: entityOf(type, payload, row.stream_id),
        type,
        payload: withDefaults(type, payload),
        ...row,
      }));
      return histories(events).map((value) => ({ kind, value }));
    }),
  );
  return evenSessionStops(rows);
}

const RECONCILE = /^command:runtime-reconcile:(startup|shutdown):/;

/**
 * A server that starts or stops ends the provider sessions of its threads. Node does it in the
 * command of each thread, ortresd in one more command after all threads. The event stays, without
 * the command it came with; the receipt of a command that did nothing else goes.
 */
export function evenSessionStops(rows) {
  const isStop = ({ kind, value }) =>
    kind === "orchestration_events" &&
    value.type === "provider-session.updated" &&
    RECONCILE.test(value.command_id);
  const others = new Set(
    rows
      .filter((row) => row.kind === "orchestration_events" && !isStop(row))
      .map(({ value }) => value.command_id),
  );
  const alone = new Set(
    rows
      .filter((row) => isStop(row) && !others.has(row.value.command_id))
      .map(({ value }) => value.command_id),
  );
  return rows
    .filter(
      ({ kind, value }) =>
        kind !== "orchestration_command_receipts" || !alone.has(value.command_id),
    )
    .map((row) => {
      if (!isStop(row)) return row;
      const command = `${RECONCILE.exec(row.value.command_id)[0]}sessions`;
      return { ...row, value: { ...row.value, command_id: command, correlation_id: command } };
    });
}

export function entityOf(type, payload, threadId) {
  return `${type.split(".")[0]}:${payload?.id ?? payload?.threadId ?? threadId}`;
}

/**
 * What the contract fills in when it reads a payload without them. ortresd stores them, and Node
 * leaves them out.
 */
const SESSION_DEFAULTS = { extensionStatuses: [] };
const DEFAULTS = {
  "provider-session.attached": SESSION_DEFAULTS,
  "provider-session.updated": SESSION_DEFAULTS,
  "provider-thread.updated": {
    pendingBackgroundTasks: [],
    contextUsage: null,
    nativeMetadata: null,
    goal: null,
  },
};

export function withDefaults(type, payload) {
  return type in DEFAULTS ? { ...DEFAULTS[type], ...payload } : payload;
}

/** What grows while a record is streamed. */
const STREAMED = new Set(["text", "updatedAt", "output"]);

function withoutStreamed(value) {
  return JSON.parse(
    JSON.stringify(value, (key, child) => (STREAMED.has(key) ? undefined : child)) ?? "null",
  );
}

/**
 * An agent that reopens its session says the thread is idle, once more before the run makes it
 * active. Node keeps that only when the run already listens, which depends on the clock.
 */
function reopened(history, { type, payload }) {
  if (type !== "provider-thread.updated" || payload?.status !== "active") return false;
  const [before, last] = history.slice(-2).map(({ item }) => item.payload);
  return (
    last?.status === "idle" &&
    [before, last].every(({ lastRunOrdinal }) => lastRunOrdinal === payload.lastRunOrdinal)
  );
}

/**
 * Items of different entities may come in any order, those of one entity may not: each item gets
 * its place among the items of its own entity. `item` names its `entity`, `type` and `payload`.
 * A streamed text arrives in as many pieces as the clock allowed, so only the finished one counts.
 */
export function histories(items) {
  const kept = new Map();
  for (const item of items) {
    const { entity, type, payload } = item;
    // Whether a run waits depends on the memory that the machine has free.
    if (payload?.waitingForCapacity === true) continue;
    const history = kept.get(entity) ?? [];
    kept.set(entity, history);
    if (reopened(history, item)) history.pop();
    const streams = payload?.streaming === true || payload?.status === "running";
    const mark = streams ? `${type} ${JSON.stringify(withoutStreamed(payload))}` : undefined;
    if (streams) {
      if (history.at(-1)?.mark === mark) history.pop();
    } else if (type === "turn-item.updated") {
      while (history.length > 0 && history.at(-1).mark !== undefined) history.pop();
    }
    history.push({ mark, item: streams ? { ...item, payload: withoutStreamed(payload) } : item });
  }
  return [...kept.values()].flatMap((history) =>
    history.map(({ item: { entity: _, ...item } }, nth) => ({ nth: nth + 1, ...item })),
  );
}

const TIME = /\d{4}-\d{2}-\d{2}T\d{2}(:|%(?:25)*3A)\d{2}\1\d{2}(?:\.\d+)?Z/g;
/** The same in milliseconds, at the end of an id such as `server:force-stop:<run>:<time>`. */
const MILLISECONDS = /(?<=:|%(?:25)*3A)1\d{12}(?!\d)/g;
/** When a usage limit resets, in seconds, at the end of the id of its notice. */
const RESET = /(?<=_hour(?::|%(?:25)*3A))1\d{9}(?!\d)/g;
/** Generated ids, the hashes of commits, which hold the time, and those in the ids of subagents. */
const GENERATED =
  /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|(?<![0-9a-f])(?:[0-9a-f]{64}|[0-9a-f]{40})(?![0-9a-f])|(?<=thread:subagent:)[0-9a-f]{16}/gi;
/** Counters of the whole server, and lengths of time. */
const COUNTERS = new Set([
  "sequence",
  "snapshotSequence",
  "promptSequence",
  "stream_version",
  "result_sequence",
  "last_sequence",
  "durationMs",
]);

/** A projection sorts its nodes by start time and then by id, so two that start together may swap. */
const inAnyOrder = (nodes) => {
  const text = (node) => JSON.stringify(node).replace(GENERATED, "<ID>");
  return nodes.toSorted((a, b) => (text(a) < text(b) ? -1 : text(a) > text(b) ? 1 : 0));
};

function mask(value, maskPaths, key) {
  if (typeof value === "string") {
    return maskPaths(value)
      .replace(TIME, "<TIME>")
      .replace(MILLISECONDS, "<TIME>")
      .replace(RESET, "<TIME>");
  }
  if (typeof value === "number") return COUNTERS.has(key) ? "<N>" : value;
  if (Array.isArray(value)) {
    const children = value.map((child) => mask(child, maskPaths));
    return key === "nodes" ? inAnyOrder(children) : children;
  }
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.entries(value)
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
      .map(([name, child]) => [mask(name, maskPaths), mask(child, maskPaths, name)]),
  );
}

const digest = (text) => NodeCrypto.createHash("sha256").update(text).digest("hex").slice(0, 16);

/**
 * The rows without what two runs of one flow cannot share: times, counters, paths, generated ids
 * and the order of the rows. An id becomes a name that says where it is used, so that a row which
 * names the wrong record still differs. Answers the rows of each kind, sorted.
 */
export function evenOut(rows, maskPaths) {
  const texts = rows.map(({ kind, value }) => ({
    kind,
    text: JSON.stringify(mask(value, maskPaths)),
  }));
  const uses = new Map();
  for (const row of texts) {
    for (const id of new Set(row.text.match(GENERATED) ?? [])) {
      uses.set(id, [...(uses.get(id) ?? []), row]);
    }
  }
  let names = new Map([...uses.keys()].map((id) => [id, ""]));
  // Each round tells apart the ids whose rows name ids that the round before told apart.
  for (let round = 0; round < 4; round += 1) {
    const next = new Map();
    for (const [id, used] of uses) {
      const places = used.map(
        ({ kind, text }) =>
          kind + text.replace(GENERATED, (other) => (other === id ? "*" : names.get(other))),
      );
      next.set(id, digest(places.sort().join("\n")));
    }
    names = next;
  }
  const sortKey = ({ kind, text }) =>
    [kind, text.replace(GENERATED, "<ID>"), text.replace(GENERATED, (id) => names.get(id))].join(
      "\n",
    );
  const sorted = texts
    .map((row) => ({ ...row, key: sortKey(row) }))
    .sort((a, b) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0));
  // An id of one row alone links nothing. The others are numbered from the records on, and only then
  // from the events, so that one event more or less does not rename them all.
  const labels = new Map();
  const isEvent = ({ kind }) => kind.endsWith("events");
  for (const { text } of [
    ...sorted.filter((row) => !isEvent(row)),
    ...sorted.filter((row) => isEvent(row)),
  ]) {
    for (const id of text.match(GENERATED) ?? []) {
      const name = names.get(id);
      if (uses.get(id).length > 1 && !labels.has(name)) {
        labels.set(name, `<ID:${labels.size + 1}>`);
      }
    }
  }
  const result = {};
  for (const { kind, text } of sorted) {
    const row = text.replace(GENERATED, (id) => labels.get(names.get(id)) ?? "<ID>");
    (result[kind] ??= []).push(JSON.parse(row));
  }
  return result;
}
