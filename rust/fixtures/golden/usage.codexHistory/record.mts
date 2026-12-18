// Runs Node's real CodexUsageHistory.resolve on the synthetic cases of scenario.json, in an
// in-memory database with Ortres's migrations (fake ids only; no real database is read). Each
// case gets its own thread, run, attempt and provider turn, and the run.updated events its
// selection or `events` give. The recording holds the tables' CREATE statements, every row the
// cases wrote (so Rust replays the same rows) and what `resolve` returned per request.
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenario.json > node.ndjson
import { readFileSync } from "node:fs";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as SqlClient from "effect/sql/SqlClient";

const src = process.env.ORTRES_SRC;
const Sqlite = await import(src + "persistence/Sqlite.ts");
const CodexUsageHistory = await import(src + "usage/CodexUsageHistory.ts");
const scenario = JSON.parse(readFileSync(process.argv[2], "utf8"));
const TABLES = [
  "orchestration_events",
  "orchestration_v2_projection_run_attempts",
  "orchestration_v2_projection_provider_turns",
];

const program = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const columns = new Map<string, any[]>();
  for (const table of TABLES) columns.set(table, yield* sql.unsafe(`PRAGMA table_info(${table})`));
  let counter = 0;
  const insert = (table: string, row: Record<string, unknown>) =>
    Effect.gen(function* () {
      const full: Record<string, unknown> = { ...row };
      for (const column of columns.get(table)!) {
        if (column.name in full || column.pk || !column.notnull || column.dflt_value !== null) continue;
        counter += 1;
        full[column.name] = /INT/i.test(column.type) ? counter : `${column.name}-${counter}`;
      }
      const names = Object.keys(full);
      yield* sql.unsafe(
        `INSERT INTO ${table} (${names.join(", ")}) VALUES (${names.map(() => "?").join(", ")})`,
        names.map((name) => full[name]) as any,
      );
    });
  const requests: any[] = [];
  for (const [index, entry] of scenario.cases.entries()) {
    const id = (prefix: string) => `${prefix}-${index}`;
    yield* insert("orchestration_v2_projection_run_attempts", {
      attempt_id: id("att"),
      thread_id: id("th"),
      provider_thread_id: id("pt"),
      run_id: id("run"),
      payload_json: JSON.stringify(entry.attemptPayload ?? { nativeThreadId: id("sess") }),
    });
    const turn = (suffix: string) =>
      insert("orchestration_v2_projection_provider_turns", {
        thread_id: id("th"),
        provider_thread_id: entry.turn?.providerThread ?? id("pt"),
        run_attempt_id: entry.turn?.attempt ?? id("att"),
        payload_json: JSON.stringify({
          nativeTurnRef: { driver: entry.turn?.driver ?? "codex", nativeId: id("t") },
          copy: suffix,
        }),
      });
    yield* turn("a");
    if (entry.duplicateTurn) yield* turn("b");
    const events =
      entry.events ??
      [{ status: "running", ...("selectionRaw" in entry ? { raw: entry.selectionRaw } : { selection: entry.selection }) }];
    for (const event of events) {
      const payload: Record<string, unknown> = {
        id: id("run"),
        activeAttemptId: event.attempt ?? id("att"),
        status: event.status,
      };
      if ("raw" in event) payload.modelSelection = event.raw;
      else if (event.selection !== undefined) payload.modelSelection = event.selection;
      yield* insert("orchestration_events", {
        aggregate_kind: event.kind ?? "thread",
        stream_id: id("th"),
        event_type: "run.updated",
        application_event_version: 2,
        payload_json: JSON.stringify(payload),
      });
    }
    const request = { sessionId: id("sess"), nativeTurnId: id("t"), model: "gpt-fake", ...entry.request };
    requests.push({ name: entry.name, request });
    if (entry.repeatRequest) requests.push({ name: entry.name + "#2", request: { ...request } });
  }
  const history = yield* CodexUsageHistory.CodexUsageHistory;
  const resolved = yield* history.resolve(requests.map((entry) => entry.request));
  const schema: string[] = [];
  const rows: Record<string, unknown[]> = {};
  for (const table of TABLES) {
    const [created] = yield* sql.unsafe(`SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?`, [table]);
    schema.push((created as any).sql);
    rows[table] = yield* sql.unsafe(`SELECT * FROM ${table} ORDER BY rowid`);
  }
  console.log(JSON.stringify({ step: "db", schema, rows }));
  for (const { name, request } of requests) {
    console.log(JSON.stringify({ step: "resolve", name, request, speed: resolved.get(request) ?? null }));
  }
});

await Effect.runPromise(
  program.pipe(
    Effect.provide(CodexUsageHistory.layer.pipe(Layer.provideMerge(Sqlite.layerMemory))),
  ),
);
