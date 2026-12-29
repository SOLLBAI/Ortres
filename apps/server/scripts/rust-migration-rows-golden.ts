// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real migrations make of made-up rows, for the Rust migrations.
import "./rust-golden-home.ts";

import * as NodeFS from "node:fs";

import { EnvironmentId, MessageId, ThreadId } from "@ortres/contracts";
import { serializeAssistantCitation } from "@ortres/shared/assistantCitations";
import { ATTACHMENT_ONLY_BOOTSTRAP_PROMPT } from "@ortres/shared/composerContextReferences";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import type * as Migrator from "effect/sql/Migrator";
import * as SqlClient from "effect/sql/SqlClient";
import type { SqlError } from "effect/sql/SqlError";

import { migrationManifest, runMigrations } from "../src/persistence/Migrations.ts";

const [output] = process.argv.slice(2);
if (output === undefined) throw new Error("Usage: rust-migration-rows-golden.ts <output.json>");

type Value = string | number | null;
type Values = Record<string, unknown>;
type Column = { name: string; type: string; notnull: number; dflt_value: Value; pk: number };
type Step =
  | { migrateTo: number }
  | { sql: string; params: ReadonlyArray<Value> }
  | { rows: unknown }
  | { rowsDigest: string }
  | { schemaDigest: string };

const FIRST_V2 = 55;
const ids: ReadonlyArray<number> = migrationManifest.map(([id]) => id);
const head = ids.at(-1)!;
const before = (id: number) => ids[ids.indexOf(id) - 1]!;
const SEARCH = "orchestration_v2_message_search";

const at = (seconds: number, start = "2026-08-01T10:00:00.000Z") =>
  new Date(Date.parse(start) + seconds * 1000).toISOString();
const quoted = (name: string) => `"${name.replaceAll('"', '""')}"`;

/** FNV-1a over 64 bits: enough to notice a difference, and a few lines in Rust. */
const digest = (text: string) => {
  let hash = 0xcbf29ce484222325n;
  for (const byte of Buffer.from(text, "utf8")) {
    hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  }
  return hash.toString(16).padStart(16, "0");
};

// Every time in the seeds is earlier than this, so a later one is the clock of the run.
const masked = (value: string) =>
  /^'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z'$/.test(value) && value > "'2026-12-01"
    ? "<clock>"
    : value;

const query = Effect.fn("query")(function* (text: string) {
  const sql = yield* SqlClient.SqlClient;
  return (yield* sql.unsafe(text)) as Array<any>;
});

/** Every row as `quote()` text. The search index is read by its terms: its blocks are SQLite's own. */
const dumpRows = Effect.gen(function* () {
  const tables = yield* query("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name");
  const dump: Record<string, unknown> = {};
  for (const { name } of tables) {
    if (name === "effect_sql_migrations" || name.startsWith(SEARCH)) continue;
    const columns = (yield* query(`PRAGMA table_xinfo(${quoted(name)})`)).map((c) => c.name);
    const found = yield* query(
      `SELECT ${columns.map((c, i) => `quote(${quoted(c)}) AS c${i}`).join(", ")} FROM ${quoted(name)} ORDER BY ${columns.map((_, i) => i + 1).join(", ")}`,
    );
    if (found.length === 0) continue;
    dump[name] = { columns, rows: found.map((row) => columns.map((_, i) => masked(row[`c${i}`]))) };
  }
  if (tables.some(({ name }) => name === SEARCH)) {
    yield* query(
      `CREATE VIRTUAL TABLE IF NOT EXISTS temp.search_terms USING fts5vocab('main', '${SEARCH}', 'instance')`,
    );
    const terms = yield* query(
      `SELECT doc || ' ' || "offset" || ' ' || term AS line FROM temp.search_terms ORDER BY doc, "offset", term`,
    );
    yield* query("DROP TABLE temp.search_terms");
    if (terms.length > 0) {
      dump[SEARCH] = {
        documents: [...new Set(terms.map(({ line }) => Number(line.split(" ")[0])))],
        terms: digest(terms.map(({ line }) => `${line}\n`).join("")),
      };
    }
  }
  return dump;
});

const lines = (dump: Record<string, any>) =>
  Object.entries(dump)
    .map(([table, { columns, rows, documents, terms }]) =>
      rows === undefined
        ? `${table}\n${documents.join(" ")}\n${terms}\n`
        : `${table}\n${columns.join("\t")}\n${rows.map((row: Array<string>) => `${row.join("\t")}\n`).join("")}`,
    )
    .join("");

const schemaDigest = Effect.gen(function* () {
  const objects = yield* query(
    "SELECT type, name, tbl_name, COALESCE(sql, '') AS sql FROM sqlite_master ORDER BY type, name",
  );
  const records = yield* query(
    "SELECT migration_id, name FROM effect_sql_migrations ORDER BY migration_id",
  );
  return digest(
    [
      ...objects.map((o) => `${o.type}\t${o.name}\t${o.tbl_name}\t${o.sql}\n`),
      ...records.map((r) => `${r.migration_id}\t${r.name}\n`),
    ].join(""),
  );
});

class Recording {
  readonly steps: Array<Step> = [];

  migrateTo(id: number) {
    this.steps.push({ migrateTo: id });
    return runMigrations({ toMigrationInclusive: id });
  }

  run(text: string, params: ReadonlyArray<Value> = []) {
    this.steps.push({ sql: text, params });
    return Effect.flatMap(SqlClient.SqlClient, (sql) => sql.unsafe(text, params as Array<Value>));
  }

  /** A row with what the test is about; other columns that must have a value get a made-up one. */
  readonly insert = Effect.fn("insert")(
    function* (this: Recording, table: string, given: Values, all = false, n = 1) {
      const columns = (yield* query(`PRAGMA table_info(${quoted(table)})`)) as Array<Column>;
      const unknown = Object.keys(given).find((key) => !columns.some((c) => c.name === key));
      if (unknown !== undefined) throw new Error(`${table} has no column ${unknown}`);
      const [{ sql: definition }] = yield* query(
        `SELECT sql FROM sqlite_master WHERE type = 'table' AND name = '${table}'`,
      );
      const entries: Array<[string, Value]> = [];
      for (const column of columns) {
        const value = given[column.name];
        if (value !== undefined) {
          entries.push([
            column.name,
            typeof value === "object" && value !== null ? JSON.stringify(value) : (value as Value),
          ]);
        } else if (all || (column.notnull === 1 && column.dflt_value === null) || column.pk > 0) {
          if (!all && column.notnull === 0 && column.type === "INTEGER") continue;
          entries.push([column.name, madeUp(column, n, definition)]);
        }
      }
      yield* this.run(
        `INSERT INTO ${table} (${entries.map(([name]) => name).join(", ")}) VALUES (${entries.map(() => "?").join(", ")})`,
        entries.map(([, value]) => value),
      );
    }.bind(this),
  );

  readonly rows = Effect.fn("rows")(
    function* (this: Recording) {
      this.steps.push({ rows: yield* dumpRows });
    }.bind(this),
  );

  readonly rowsDigest = Effect.fn("rowsDigest")(
    function* (this: Recording) {
      this.steps.push({ rowsDigest: digest(lines(yield* dumpRows)) });
    }.bind(this),
  );

  readonly schema = Effect.fn("schema")(
    function* (this: Recording) {
      this.steps.push({ schemaDigest: yield* schemaDigest });
    }.bind(this),
  );
}

const madeUp = (column: Column, n: number, definition: string): Value => {
  const allowed = new RegExp(`\\b${column.name}\\s+IN\\s*\\(([^)]*)\\)`).exec(definition)?.[1];
  if (allowed !== undefined) {
    const choices = allowed.split(",").map((choice) => choice.trim());
    const choice = choices[n % choices.length]!;
    return choice.startsWith("'") ? choice.slice(1, -1) : Number(choice);
  }
  if (column.type === "INTEGER") return n;
  if (column.name.endsWith("s_json")) return "[]";
  if (column.name.endsWith("_json")) return JSON.stringify({ note: `${column.name}-${n}` });
  if (/(_at|_until|_start|_end|^at|deadline)$/.test(column.name)) return at(n);
  return `${column.name}-${n}`;
};

type Work = Generator<
  Effect.Effect<unknown, SqlError | Migrator.MigrationError, SqlClient.SqlClient>,
  void,
  any
>;
type Seed = (into: Recording) => Work;

const event = (
  type: string,
  stream: string,
  version: number,
  payload: unknown,
  more: Values = {},
): Values => ({
  event_id: `${stream}:${version}`,
  aggregate_kind: type.split(".")[0],
  stream_id: stream,
  stream_version: version,
  event_type: type,
  occurred_at: at(version),
  actor_kind: "client",
  payload_json: payload,
  metadata_json: {},
  ...more,
});

const events = "orchestration_events";
const v2Threads = "orchestration_v2_projection_threads";
const messages = "orchestration_v2_projection_messages";
const turnItems = "orchestration_v2_projection_turn_items";

const linked = {
  projectId: "project-1",
  repository: "Acme/Web",
  number: 42,
  url: "https://github.com/Acme/Web/pull/42",
};
const links: Record<string, Values> = {
  github: linked,
  forgejo: { ...linked, url: "http://forge.example:3000/acme/web/pulls/42" },
  gitlab: { ...linked, url: "https://gitlab.example/Group/Sub/Web/-/merge_requests/42" },
  bitbucket: { ...linked, url: "https://bitbucket.org/acme/web/pull-requests/42/diff" },
  azure: { ...linked, url: "https://dev.azure.com/Org/Project/_git/Web/pullrequest/42" },
  visualstudio: {
    ...linked,
    url: "https://org.visualstudio.com/DefaultCollection/Project/_git/Web/pullrequest/42",
  },
  "other-number": { ...linked, number: 43 },
  "other-page": {
    ...linked,
    repository: " Acme/Web ",
    url: "https://GitHub.com/acme/web/issues/42",
  },
  "no-url": { ...linked, url: "acme/web#42" },
};

const citation = (text: string, comment?: string) =>
  serializeAssistantCitation({
    version: 1,
    environmentId: EnvironmentId.make("environment-1"),
    threadId: ThreadId.make("thread-quoted"),
    messageId: MessageId.make("message-quoted"),
    text,
    ...(comment === undefined ? {} : { comment }),
    start: 0,
    end: text.length,
    prefix: "",
    suffix: "",
  });

/** Messages of every kind the search index takes or leaves out. */
const searchMessages = function* (into: Recording, prefix: string) {
  const insert = (id: string, text: unknown, more: Values = {}) =>
    into.insert(messages, {
      message_id: `${prefix}${id}`,
      thread_id: "thread-1",
      role: "user",
      streaming: 0,
      payload_json: { text },
      ...more,
    });
  yield* insert("user", `${prefix}plain Résumé, the kittiwake’s nest`);
  yield* insert("assistant", `${prefix}answer`, { role: "assistant" });
  yield* insert("streaming", `${prefix}half an ans`, { role: "assistant", streaming: 1 });
  yield* insert("system", `${prefix}system text`, { role: "system" });
  yield* insert("notice", null, {
    payload_json: { text: `${prefix}notice`, createdBy: "agent" },
  });
  yield* insert("subagent", `${prefix}of a subagent`, { thread_id: "thread-subagent" });
  yield* insert("placeholder", ATTACHMENT_ONLY_BOOTSTRAP_PROMPT);
  yield* insert("ultrathink", `ULTRATHINK:\u00a0\n${ATTACHMENT_ONLY_BOOTSTRAP_PROMPT}`);
  yield* insert("no-text", null);
};

const subagentThread = (into: Recording) =>
  into.insert(v2Threads, {
    thread_id: "thread-subagent",
    payload_json: { lineage: { relationshipToParent: "subagent" } },
  });

/** Rows for one migration, inserted just before it. */
const seeds: Record<number, Seed> = {
  *6(into) {
    yield* into.insert("projection_thread_sessions", { thread_id: "thread-1", status: "ready" });
    yield* into.insert("projection_thread_sessions", {}, true, 2);
  },
  *10(into) {
    yield* into.insert("projection_threads", {});
    yield* into.insert("projection_threads", {}, true, 2);
  },
  *11(into) {
    const created = "thread.created";
    yield* into.insert(events, event(created, "missing", 1, { model: "gpt-5" }));
    yield* into.insert(events, event(created, "set", 1, { runtimeMode: "approval-required" }));
    yield* into.insert(events, event(created, "null", 1, { runtimeMode: null }));
    yield* into.insert(events, event("thread.meta-updated", "missing", 2, { title: "Other" }));
  },
  *16(into) {
    for (const [n, model] of [null, "Claude-Opus", "gpt-5"].entries()) {
      yield* into.insert("projection_projects", { project_id: `p${n}`, default_model: model });
    }
    for (const [id, model, provider] of [
      ["claude", "my-CLAUDE", undefined],
      ["codex", "gpt-5", undefined],
      ["session", "gpt-5", "cursor"],
      ["unnamed", "claude-x", null],
    ] as const) {
      yield* into.insert("projection_threads", { thread_id: id, model });
      if (provider !== undefined) {
        yield* into.insert("projection_thread_sessions", {
          thread_id: id,
          provider_name: provider,
        });
      }
    }
    const both = { codex: { effort: "high" }, claudeAgent: { thinking: true } };
    const choices: Array<[Value, Value | undefined, unknown]> = [
      [null, undefined, undefined],
      ["gpt-5", undefined, undefined],
      ["claude-x", undefined, both],
      ["gpt-5", undefined, both],
      ["gpt-5", "claudeAgent", { codex: { effort: "low" } }],
      ["claude-x", "codex", { claudeAgent: { effort: "max" } }],
      ["gpt-5", undefined, { effort: "flat", none: null }],
      ["claude-x", "cursor", {}],
    ];
    for (const [n, [model, provider, options]] of choices.entries()) {
      yield* into.insert(
        events,
        event(n % 2 === 0 ? "project.created" : "project.meta-updated", `project-${n}`, 1, {
          title: "Kept",
          defaultModel: model,
          defaultProvider: provider,
          defaultModelOptions: options,
        }),
      );
      yield* into.insert(
        events,
        event(
          ["thread.created", "thread.meta-updated", "thread.turn-start-requested"][n % 3]!,
          `thread-${n}`,
          1,
          { title: "Kept", model, provider, modelOptions: options },
        ),
      );
    }
    yield* into.insert(events, event("thread.created", "modelless", 1, { title: "None" }));
    yield* into.insert(events, event("thread.deleted", "other", 1, { model: "gpt-5" }));
    yield* into.insert(
      events,
      event("thread.created", "canonical", 1, { modelSelection: { provider: "x" }, model: "y" }),
    );
  },
  *24(into) {
    const activity = (id: string, thread: string, kind: string, seconds: number, payload: Values) =>
      into.insert("projection_thread_activities", {
        activity_id: id,
        thread_id: thread,
        kind,
        payload_json: payload,
        created_at: at(seconds),
      });
    for (const [n, latest] of [null, "turn-1", "turn-2", null].entries()) {
      yield* into.insert("projection_threads", { thread_id: `t${n}`, latest_turn_id: latest });
    }
    for (const id of ["open", "accepted", "odd", "answered", "stale", "failed"]) {
      yield* activity(`a-${id}`, "t0", "approval.requested", 1, { requestId: id });
      yield* activity(`b-${id}`, "t1", "approval.requested", 2, { requestId: id });
    }
    yield* activity("nameless", "t0", "approval.requested", 1, {});
    yield* activity("r1", "t0", "approval.resolved", 3, {
      requestId: "accepted",
      decision: "decline",
    });
    yield* activity("r2", "t0", "approval.resolved", 4, {
      requestId: "accepted",
      decision: "accept",
    });
    yield* activity("r3", "t0", "approval.resolved", 4, { requestId: "odd", decision: "maybe" });
    const failure = "provider.approval.respond.failed";
    yield* activity("f1", "t0", failure, 5, {
      requestId: "stale",
      detail: "Unknown pending PERMISSION request",
    });
    yield* activity("f2", "t0", failure, 5, { requestId: "failed", detail: "Timed out" });
    const answer = "thread.approval-response-requested";
    yield* into.insert(
      events,
      event(answer, "t0", 1, { requestId: "answered", decision: "cancel" }),
    );
    yield* into.insert(
      events,
      event(answer, "t0", 2, { requestId: "answered", decision: "acceptForSession" }),
    );
    for (const [id, role, seconds] of [
      ["m1", "user", 1],
      ["m2", "user", 9],
      ["m3", "assistant", 12],
    ] as const) {
      yield* into.insert("projection_thread_messages", {
        message_id: id,
        thread_id: "t0",
        role,
        created_at: at(seconds),
      });
    }
    for (const id of ["u1", "u2", "u3", "u4"]) {
      yield* activity(`q-${id}`, "t1", "user-input.requested", 1, { requestId: id });
    }
    yield* activity("q2", "t1", "user-input.resolved", 2, { requestId: "u2" });
    const input = "provider.user-input.respond.failed";
    yield* activity("q3", "t1", input, 2, {
      requestId: "u3",
      detail: "Stale pending user-input request",
    });
    yield* activity("q4", "t1", input, 2, { requestId: "u4", detail: "Socket closed" });
    for (const [id, thread, turn, implemented, seconds] of [
      ["p1", "t1", "turn-1", null, 1],
      ["p2", "t1", "turn-9", at(9), 9],
      ["p3", "t2", "turn-2", null, 1],
      ["p4", "t2", "turn-2", at(3), 3],
      ["p5", "t3", null, null, 1],
    ] as const) {
      yield* into.insert("projection_thread_proposed_plans", {
        plan_id: id,
        thread_id: thread,
        turn_id: turn,
        implemented_at: implemented,
        updated_at: at(seconds),
      });
    }
  },
  *25(into) {
    yield* into.insert("projection_threads", { thread_id: "t1", pending_approval_count: 7 });
    yield* into.insert("projection_threads", { thread_id: "t2", pending_approval_count: 3 });
    for (const [id, status] of [
      ["real", "pending"],
      ["settled", "resolved"],
      ["orphan", "pending"],
    ] as const) {
      yield* into.insert("projection_pending_approvals", {
        request_id: id,
        thread_id: "t1",
        status,
      });
      if (id === "orphan") continue;
      yield* into.insert("projection_thread_activities", {
        activity_id: id,
        kind: "approval.requested",
        payload_json: { requestId: id },
      });
    }
  },
  *26(into) {
    const options = [
      { effort: "high", blank: "  ", fast: true, slow: false, n: 3, none: null, deep: { a: 1 } },
      {},
      [{ id: "effort", value: "high" }],
      undefined,
    ];
    for (const [n, value] of options.entries()) {
      const selection = { provider: "codex", model: "gpt-5", options: value };
      yield* into.insert("projection_threads", {
        thread_id: `t${n}`,
        model_selection_json: selection,
      });
      yield* into.insert("projection_projects", {
        project_id: `p${n}`,
        default_model_selection_json: selection,
      });
      yield* into.insert(
        events,
        event(
          ["thread.created", "thread.meta-updated", "thread.turn-start-requested"][n % 3]!,
          `t${n}`,
          1,
          { modelSelection: selection },
        ),
      );
      yield* into.insert(
        events,
        event(n % 2 === 0 ? "project.created" : "project.meta-updated", `p${n}`, 1, {
          defaultModelSelection: selection,
        }),
      );
    }
    yield* into.insert("projection_threads", { thread_id: "none", model_selection_json: null });
    yield* into.insert(
      events,
      event("thread.deleted", "other", 1, { modelSelection: { options: { a: "b" } } }),
    );
  },
  *31(into) {
    yield* into.insert("auth_pairing_links", {}, true);
    yield* into.insert("auth_sessions", {}, true);
  },
  *44(into) {
    const selection = { provider: "codex", model: "gpt-5" };
    const project = function* (id: string, created: unknown, updated?: unknown) {
      yield* into.insert("projection_projects", {
        project_id: id,
        default_model_selection_json: selection,
      });
      yield* into.insert(events, event("project.created", id, 1, created));
      if (updated !== undefined) {
        yield* into.insert(events, event("project.meta-updated", id, 2, updated));
      }
    };
    yield* project("automatic", { defaultModelSelection: selection });
    yield* project(
      "chosen",
      { defaultModelSelection: selection },
      { defaultModelSelection: selection },
    );
    yield* project("reset", { defaultModelSelection: selection }, { defaultModelSelection: null });
    yield* project("renamed", { defaultModelSelection: selection }, { title: "Renamed" });
    yield* project("empty", { defaultModelSelection: null });
    yield* project("absent", {});
  },
  *46(into) {
    const settled = at(100);
    const thread = function* (id: string, more: Values = {}, eventMore: Values = {}) {
      yield* into.insert("projection_threads", {
        thread_id: id,
        settled_override: "settled",
        settled_at: settled,
        ...more,
      });
      yield* into.insert(
        events,
        event(
          "thread.settled",
          id,
          1,
          { settledAt: settled },
          {
            occurred_at: settled,
            actor_kind: "server",
            command_id: `server:auto-settle:${id}`,
            ...eventMore,
          },
        ),
      );
    };
    yield* thread("idle");
    yield* thread("message");
    yield* thread("turn");
    yield* thread("by-hand", {}, { actor_kind: "client" });
    yield* thread("moved", { settled_at: at(101) });
    yield* thread("active", { settled_override: "active" });
    for (const [id, role, created] of [
      ["m1", "user", at(10)],
      ["m2", "user", "2026-08-01T12:00:30.000+02:00"],
      ["m3", "assistant", at(40)],
      ["m4", "user", at(200)],
      ["m5", "user", "not a time"],
    ] as const) {
      yield* into.insert("projection_thread_messages", {
        message_id: id,
        thread_id: "message",
        role,
        created_at: created,
      });
    }
    yield* into.insert("projection_turns", {
      thread_id: "turn",
      requested_at: at(1),
      started_at: at(2),
      completed_at: at(50),
    });
    yield* into.insert("projection_turns", {
      thread_id: "turn",
      turn_id: "later",
      requested_at: at(99),
      completed_at: at(150),
    });
  },
  *50(into) {
    const values: Record<string, unknown> = {
      ...links,
      "no-number": { ...linked, number: "42" },
      fraction: { ...linked, number: 1.5 },
      zero: { ...linked, number: 0 },
      blank: { ...linked, repository: "  " },
      "not-json": "{",
      list: [],
      null: "null",
      none: null,
    };
    for (const [id, value] of Object.entries(values)) {
      yield* into.insert("projection_threads", { thread_id: id, linked_pull_request_json: value });
    }
  },
  *63(into) {
    for (const table of [
      "projection_thread_activities",
      "projection_turns",
      "projection_thread_proposed_plans",
      "projection_pending_approvals",
      "projection_state",
      "checkpoint_diff_blobs",
      "projection_threads",
    ]) {
      yield* into.insert(table, {}, true);
    }
  },
  *64(into) {
    const thread = function* (id: string, payload: unknown, more: Values = {}) {
      yield* into.insert(v2Threads, { thread_id: id, payload_json: payload, updated_at: at(7) });
      yield* into.insert(
        events,
        event("thread.created", id, 1, payload, { application_event_version: 2, ...more }),
      );
    };
    for (const [id, linkedPullRequest] of Object.entries(links)) {
      yield* thread(id, { id, linkedPullRequest, updatedAt: at(8) });
    }
    yield* thread("empty", { linkedPullRequest: linked, pullRequests: [], updatedAt: at(8) });
    yield* thread("unlinked", { linkedPullRequest: null, updatedAt: at(8) });
    yield* thread(
      "v1",
      { linkedPullRequest: linked, updatedAt: at(8) },
      { application_event_version: 1 },
    );
    yield* thread("not-json", "{");
  },
  *66(into) {
    yield* settlements(into);
  },
  *69(into) {
    yield* subagentThread(into);
    yield* searchMessages(into, "before");
  },
  *74(into) {
    yield* subagentThread(into);
    yield* searchMessages(into, "indexed");
  },
  *75(into) {
    for (const [id, payload] of Object.entries({
      delivered: { completionDelivery: { state: "delivered" } },
      stateless: { completionDelivery: {} },
      none: { completionDelivery: null },
      missing: {},
      "not-json": "{",
    })) {
      yield* into.insert("orchestration_v2_projection_subagents", {
        subagent_id: id,
        payload_json: payload,
      });
    }
  },
  *77(into) {
    for (const [id, payload] of Object.entries({
      true: { settledOverride: true, title: "a" },
      false: { settledOverride: false },
      settled: { settledOverride: "settled" },
      null: { settledOverride: null },
      missing: {},
    })) {
      yield* into.insert(v2Threads, { thread_id: id, payload_json: payload });
    }
  },
  *80(into) {
    yield* into.insert("scheduled_tasks", { task_id: "new", thread_id: null });
    yield* into.insert("scheduled_tasks", { task_id: "continued", thread_id: "thread-1" });
  },
  *103(into) {
    for (const [id, text] of Object.entries({
      quoted: `${citation("A lighthouse guides ships safely.", "what is it?")} quiet lantern`,
      accented: citation("The kittiwake’s résumé"),
      twice: `${citation("one")} and ${citation("two")} [\\_\\_init\\_\\_.py](src/__init__.py)`,
      plain: "quiet lantern [\\_\\_init\\_\\_.py](src/__init__.py)",
      invalid: "[Assistant quote](t3-citation://v1/not-a-citation)",
      number: 20261001,
    })) {
      yield* into.insert(messages, {
        message_id: id,
        role: "user",
        streaming: 0,
        payload_json: { text, about: "t3-citation://" },
      });
    }
  },
  *107(into) {
    yield* countedItems(into);
  },
  *109(into) {
    const project = function* (id: string, payload: unknown, type = "project.meta-updated") {
      yield* into.insert("projection_projects", { project_id: id });
      yield* into.insert(events, event(type, id, 1, payload));
    };
    yield* project("renamed", { title: "New" });
    yield* project("null", { title: null });
    yield* project("other", { workspaceRoot: "/x" });
    yield* project("created", { title: "First" }, "project.created");
  },
  *117(into) {
    for (const [n, payload] of [
      { output: "htmlRender" },
      { app: "t3McpApp" },
      { viewedImagePath: "/a.png" },
      { toolName: "mcp__x__delegate_task" },
      { toolName: "send_to_user" },
      { sentMessage: 1 },
      { SENTMESSAGE: 1 },
      { toolName: "read" },
    ].entries()) {
      yield* into.insert(turnItems, {
        turn_item_id: `i${n}`,
        ordinal: n,
        type: "dynamic_tool",
        payload_json: payload,
      });
    }
    yield* into.insert(turnItems, {
      turn_item_id: "message",
      ordinal: 90,
      type: "message",
      payload_json: { sentMessage: 1 },
    });
  },
  *118(into) {
    const thread = function* (
      id: string,
      job?: Values,
      regeneration: unknown = { requestId: `r-${id}` },
    ) {
      yield* into.insert(v2Threads, {
        thread_id: id,
        payload_json: { titleRegeneration: regeneration, title: id },
      });
      if (job === undefined) return;
      yield* into.insert("orchestration_v2_effect_outbox", {
        effect_id: `e-${id}`,
        command_id: `r-${id}`,
        thread_id: id,
        effect_type: "thread-title.generate",
        status: "pending",
        ...job,
      });
    };
    yield* thread("jobless");
    yield* thread("pending", {});
    yield* thread("running", { status: "running" });
    yield* thread("done", { status: "succeeded" });
    yield* thread("older", { command_id: "r-before" });
    yield* thread("other-job", { effect_type: "other" });
    yield* thread("null", undefined, null);
  },
  *124(into) {
    yield* countedItems(into);
  },
  *136(into) {
    for (const [id, status, parent, input] of [
      ["skipped", "skipped", null, { a: 1 }],
      ["empty", "skipped", null, null],
      ["child", "skipped", "skipped", { a: 1 }],
      ["done", "completed", null, { a: 1 }],
    ] as const) {
      yield* into.insert("workflow_runs", {
        run_id: id,
        idempotency_key: id,
        status,
        parent_run_id: parent,
        input_json: input,
      });
    }
  },
  *141(into) {
    for (const [id, status, completed] of [
      ["backlog", "backlog", null],
      ["completed", "completed", null],
      ["dated", "completed", at(60)],
      ["todo", "todo", null],
      ["cancelled", "cancelled", at(61)],
    ] as const) {
      yield* into.insert("agent_tasks", { task_id: id, status, completed_at: completed });
    }
  },
};

const countedItems = function* (into: Recording) {
  for (const [id, thread, ordinal, status] of [
    ["r1", "t1", 1, "completed"],
    ["r2", "t1", 2, "rolled_back"],
  ] as const) {
    yield* into.insert("orchestration_v2_projection_runs", {
      run_id: id,
      thread_id: thread,
      ordinal,
      status,
    });
  }
  for (const [n, [thread, run]] of (
    [
      ["t1", "r1"],
      ["t1", "r1"],
      ["t1", "r2"],
      ["t1", null],
      ["t1", "gone"],
      ["t2", null],
      ["t3", "gone"],
    ] as const
  ).entries()) {
    yield* into.insert(turnItems, {
      turn_item_id: `i${n}`,
      thread_id: thread,
      run_id: run,
      ordinal: n,
      type: "message",
    });
  }
};

/** A burst of settlements, each thread with another history before it, and some that do not count. */
const settlements = function* (into: Recording) {
  const session = (status: string, activeTurnId: string | null, updatedAt: string | null) => ({
    session: { status, activeTurnId, updatedAt },
  });
  const said = (turnId: string, streaming: boolean, seconds: number) => ({
    role: "assistant",
    turnId,
    streaming,
    createdAt: at(seconds),
    updatedAt: at(seconds + 1),
  });
  const histories: Record<string, Array<[string, unknown]>> = {
    untouched: [["thread.created", {}]],
    requested: [["thread.turn-start-requested", { createdAt: at(20) }]],
    ready: [
      ["thread.session-set", session("running", "a", at(5))],
      ["thread.session-set", session("ready", null, at(30))],
      ["thread.session-set", session("stopped", null, at(60))],
    ],
    failed: [
      ["thread.session-set", session("running", "a", at(5))],
      ["thread.session-set", session("error", null, "no time")],
    ],
    replaced: [
      ["thread.session-set", session("running", "a", at(5))],
      ["thread.session-set", session("running", "b", at(33))],
      ["thread.message-sent", said("b", true, 40)],
    ],
    answered: [
      ["thread.message-sent", said("a", true, 10)],
      ["thread.message-sent", said("a", false, 34)],
      ["thread.message-sent", said("a", false, 36)],
      ["thread.message-sent", { ...said("c", false, 80), role: "user" }],
    ],
    interrupted: [
      ["thread.session-set", session("running", "a", at(5))],
      ["thread.turn-interrupt-requested", { turnId: "a", createdAt: at(37) }],
      ["thread.turn-interrupt-requested", { createdAt: at(70) }],
      ["thread.session-set", session("interrupted", null, at(71))],
    ],
    resumed: [
      ["thread.turn-interrupt-requested", { turnId: "a", createdAt: at(6) }],
      ["thread.session-set", session("running", "a", at(8))],
      ["thread.session-set", session("idle", null, at(38))],
    ],
    reverted: [
      ["thread.session-set", session("running", "a", at(5))],
      ["thread.turn-diff-completed", { turnId: "a", completedAt: at(39), checkpointTurnCount: 2 }],
      ["thread.reverted", { turnCount: 1 }],
      ["thread.session-set", session("ready", null, at(72))],
    ],
    diffed: [
      ["thread.turn-diff-completed", { turnId: "a", completedAt: at(41), checkpointTurnCount: 1 }],
      ["thread.session-set", session("ready", null, at(73))],
    ],
    recreated: [
      ["thread.session-set", session("running", "a", at(5))],
      ["thread.created", {}],
      ["thread.session-set", session("ready", null, at(74))],
    ],
    messaged: [],
  };
  const settle = (id: string, settledAt: string, more: Values = {}) =>
    into.insert(
      events,
      event(
        "thread.settled",
        id,
        90,
        { settledAt },
        {
          event_id: `${id}:settled`,
          occurred_at: settledAt,
          metadata_json: { origin: { appVersion: "0.0.36" } },
          ...more,
        },
      ),
    );
  const threads = function* (id: string, settledAt: string, settledOverride = "settled") {
    yield* into.insert("projection_threads", {
      thread_id: id,
      created_at: at(0),
      settled_override: settledOverride,
      settled_at: settledAt,
    });
    const payload = { createdAt: at(0), settledOverride, settledAt };
    yield* into.insert(v2Threads, { thread_id: id, payload_json: payload });
    yield* into.insert(
      events,
      event("thread.metadata-updated", id, 91, payload, { application_event_version: 2 }),
    );
  };
  for (const [n, [id, history]] of Object.entries(histories).entries()) {
    const settledAt = at(1000 + n * 9);
    yield* threads(id, settledAt);
    for (const [index, [type, payload]] of history.entries()) {
      yield* into.insert(events, event(type, id, index + 1, payload));
    }
    yield* settle(id, settledAt);
  }
  for (const [id, seconds] of [
    ["m1", 45],
    ["m2", 5000],
  ] as const) {
    yield* into.insert("projection_thread_messages", {
      message_id: id,
      thread_id: "messaged",
      role: "user",
      created_at: at(seconds),
    });
  }
  // In the burst's time but not part of it, then one alone, then one changed since.
  yield* threads("newer-build", at(1010));
  yield* settle("newer-build", at(1010), {
    metadata_json: { origin: { appVersion: "0.0.39" } },
  });
  yield* threads("alone", at(5000));
  yield* settle("alone", at(5000));
  yield* threads("reopened", at(1020), "active");
  yield* settle("reopened", at(1020));
};

/** More rows than a page of the migrations that read 500 at a time. */
const pages: Record<string, [number, ReadonlyArray<[string, ReadonlyArray<Value>]>]> = {
  links: [
    64,
    [
      [
        `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1001)
         INSERT INTO ${v2Threads} (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, payload_json)
         SELECT printf('t%05d', i), 'p', 't', 'codex', 'full-access', 'default', ?1, ?1, json_object('linkedPullRequest', json(?2)) FROM n`,
        [at(1), JSON.stringify(linked)],
      ],
      [
        `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1001)
         INSERT INTO orchestration_events (event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json, application_event_version)
         SELECT 'e' || i, 'thread', 't', i, 'thread.created', ?1, 'client', json_object('updatedAt', ?1, 'linkedPullRequest', json(?2)), '{}', 2 FROM n`,
        [at(1), JSON.stringify(linked)],
      ],
    ],
  ],
  "long-history": [
    66,
    [
      [
        `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10)
         INSERT INTO projection_threads (thread_id, project_id, title, created_at, updated_at, settled_override, settled_at)
         SELECT 't' || i, 'p', 't', ?1, ?1, 'settled', ?2 FROM n`,
        [at(1), at(9000)],
      ],
      [
        `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1001)
         INSERT INTO orchestration_events (event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json)
         SELECT 'e' || i, 'thread', 't1', i, 'thread.turn-start-requested', ?1, 'client',
           json_object('createdAt', strftime('%Y-%m-%dT%H:%M:%S.000Z', ?1, '+' || i || ' seconds')), '{}' FROM n`,
        [at(1)],
      ],
      [
        `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10)
         INSERT INTO orchestration_events (event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json)
         SELECT 's' || i, 'thread', 't' || i, 5000, 'thread.settled', ?1, 'client', json_object('settledAt', ?1), ?2 FROM n`,
        [at(9000), JSON.stringify({ origin: { appVersion: "0.0.38" } })],
      ],
    ],
  ],
  citations: [
    103,
    [
      [
        `WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1001)
         INSERT INTO ${messages} (message_id, thread_id, role, streaming, created_at, updated_at, payload_json)
         SELECT printf('m%05d', i), 't', 'user', 0, ?1, ?1, json_object('text', ?2) FROM n`,
        [at(1), citation("quiet lantern")],
      ],
    ],
  ],
};

const record = (name: string, run: (into: Recording) => Work) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const into = new Recording();
      yield* run(into);
      return { name, steps: into.steps };
    }).pipe(Effect.provide(NodeSqliteClient.layer({ filename: ":memory:" }))),
  );

const cases: Array<{ name: string; steps: Array<Step> }> = [];

// Two rows in every table, from the first V2 head on and in each table as soon as it exists: one
// with every column set and one with only what must be.
cases.push(
  await record("every table", function* (into) {
    const filled = new Set<string>();
    for (const id of ids.filter((entry) => entry >= FIRST_V2)) {
      yield* into.migrateTo(id);
      yield* into.schema();
      yield* into.rowsDigest();
      const tables = yield* query(
        `SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '${SEARCH}%'
           AND name NOT IN ('effect_sql_migrations', 'orchestration_v2_projection_metadata')
           AND name NOT LIKE '%item_counts' ORDER BY name = 'scheduled_tasks' DESC, name`,
      );
      for (const { name } of tables) {
        if (filled.has(name)) continue;
        filled.add(name);
        yield* into.insert(name, {}, true, 1);
        yield* into.insert(name, {}, false, 2);
      }
    }
    yield* into.rows();
  }),
);

for (const [key, seed] of Object.entries(seeds)) {
  const id = Number(key);
  cases.push(
    await record(
      `${id} ${migrationManifest.find(([entry]) => entry === id)![1]}`,
      function* (into) {
        yield* into.migrateTo(before(id));
        yield* seed(into);
        yield* into.migrateTo(id);
        yield* into.rows();
        if (id >= 69) {
          // What the triggers of this head do with new rows is part of what the migration left.
          yield* searchMessages(into, "after");
          yield* into.run(
            `UPDATE ${messages} SET streaming = 0 WHERE message_id = 'afterstreaming'`,
          );
          yield* into.run(`DELETE FROM ${messages} WHERE message_id = 'afteruser'`);
          yield* into.rowsDigest();
        }
        yield* into.migrateTo(head);
        yield* into.rowsDigest();
      },
    ),
  );
}

for (const [name, [id, statements]] of Object.entries(pages)) {
  cases.push(
    await record(`pages of ${name}`, function* (into) {
      yield* into.migrateTo(before(id));
      for (const [text, params] of statements) yield* into.run(text, params);
      yield* into.migrateTo(id);
      yield* into.rowsDigest();
      yield* into.migrateTo(head);
      yield* into.rowsDigest();
    }),
  );
}

NodeFS.writeFileSync(output, `${JSON.stringify({ cases }, null, 1)}\n`);
console.error(cases.map(({ name, steps }) => `${name}: ${steps.length} steps`).join("\n"));
