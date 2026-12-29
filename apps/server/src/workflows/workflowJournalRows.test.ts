// @effect-diagnostics nodeBuiltinImport:off -- Reads recorded fixtures.
// The two engines take unfinished runs from each other: ortresdJournal.ts here, `cluster_rows.rs` in
// rust/crates/ortresd/src/workflows/workflow_engine. Both sides test against the same rows:
// `node.json` is what this engine wrote, `journal.json` the same runs as ortresd keeps them, and
// `moved.json` what this engine has after it took those and ended two. Delete the first or the last
// to record it again.
import * as NodeFS from "node:fs";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as NodeSqliteClient from "@ortres/shared/nodeSqliteClient";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";
import * as TestClock from "effect/testing/TestClock";

import WorkflowsMigration from "../persistence/Migrations/133_Workflows.ts";
import WorkflowSkippedRunsMigration from "../persistence/Migrations/136_WorkflowSkippedRuns.ts";
import WorkflowRunTagsMigration from "../persistence/Migrations/138_WorkflowRunTags.ts";
import { sleep, step, wait, workflow } from "./workflow.ts";
import * as WorkflowEngine from "./WorkflowEngine.ts";
import { WorkflowAgents } from "./WorkflowAgents.ts";
import { unavailable, WorkflowForge } from "./WorkflowForge.ts";
import * as Workflows from "./Workflows.ts";
import type { WorkflowRun } from "./WorkflowStore.ts";

const fixture = (name: string) =>
  new URL(`../../../../rust/fixtures/workflow_journal/${name}`, import.meta.url);
const readFixture = (name: string) =>
  JSON.parse(NodeFS.readFileSync(fixture(name), "utf8")) as Recorded;

type Row = Record<string, unknown>;
type Recorded = Readonly<Record<string, ReadonlyArray<Row>>>;
const STORE = ["workflow_runs", "workflow_steps", "workflow_waits"];
const ENGINE = ["cluster_messages", "cluster_replies"];
const MODES = ["wait", "fail", "sleep", "slept", "twice"] as const;
type Mode = (typeof MODES)[number];
const once = { retry: { times: 0 } } as const;

const moverOf = (counts: Ref.Ref<Record<string, number>>, failures: Ref.Ref<number>) => {
  const count = (name: string) =>
    Ref.updateAndGet(counts, (all) => ({ ...all, [name]: (all[name] ?? 0) + 1 })).pipe(
      Effect.map((all) => all[name]!),
    );
  return workflow(
    "mover",
    {
      version: 1,
      payload: Schema.Struct({
        mode: Schema.Literals(MODES),
      }),
      returns: Schema.Number,
    },
    ({ mode }) =>
      Effect.gen(function* () {
        const first = yield* step(
          "first",
          { returns: Schema.Number, ...once },
          count(`${mode} first`),
        );
        yield* step("nothing", { returns: Schema.Void, ...once }, Effect.void);
        if (mode === "fail") {
          yield* step(
            "breaks",
            { returns: Schema.Number, ...once },
            Effect.flatMap(
              Ref.getAndUpdate(failures, (left) => Math.max(0, left - 1)),
              (left) => (left > 0 ? Effect.fail("not today") : count("fail breaks")),
            ),
          );
        }
        if (mode === "sleep") yield* sleep("nap", "1 hour");
        if (mode === "slept") yield* sleep("wink", "1 second");
        if (mode === "twice") yield* wait("before", { returns: Schema.String });
        if (mode !== "sleep") yield* wait("go", { returns: Schema.String });
        const last = yield* step(
          "last",
          { returns: Schema.Number, ...once },
          count(`${mode} last`),
        );
        return first + last;
      }),
  );
};

const server = Effect.fnUntraced(function* () {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const directory = yield* fileSystem.makeTempDirectoryScoped({ prefix: "ortres-journal-" });
  const database = NodeSqliteClient.layer({ filename: path.join(directory, "state.sqlite") });
  yield* WorkflowsMigration.pipe(
    Effect.andThen(WorkflowSkippedRunsMigration),
    Effect.andThen(WorkflowRunTagsMigration),
    Effect.provide(database),
  );
  const counts = yield* Ref.make<Record<string, number>>({});
  const failures = yield* Ref.make(0);
  const agents = WorkflowAgents.of({
    start: () => Effect.die("no agents here"),
    result: () => Effect.never,
    interrupt: () => Effect.die("no agents here"),
  });
  const engine = WorkflowEngine.layer([moverOf(counts, failures)]).pipe(
    Layer.provide(Layer.succeed(WorkflowAgents, agents)),
    Layer.provide(Layer.succeed(WorkflowForge, unavailable)),
    Layer.provide(database),
    Layer.provide(NodeCrypto.layer),
  );
  const boot = <A, E>(use: Effect.Effect<A, E, Workflows.Workflows>) =>
    Effect.raceFirst(
      Effect.scoped(Effect.provide(use, engine)),
      Effect.forever(TestClock.adjust("1 second")),
    );
  return { database, counts, failures, boot };
});

const dump = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const tables: Record<string, ReadonlyArray<Row>> = {};
  for (const table of [...STORE, ...ENGINE]) {
    const rows = yield* sql.unsafe<Row>(`SELECT * FROM ${table} ORDER BY rowid`);
    // Ids do not fit a double: as text, they stay whole.
    tables[table] = rows.map((row) =>
      Object.fromEntries(
        Object.entries(row).map(([column, value]) => [
          column,
          typeof value !== "bigint"
            ? value
            : column === "id" || column.endsWith("_id")
              ? String(value)
              : Number(value),
        ]),
      ),
    );
  }
  return tables;
}).pipe(Effect.provideService(SqlClient.SafeIntegers, true));

/** Rows without what differs from one recording to the next, by the message they belong to. */
const comparable = (recorded: Recorded) => {
  const replies = new Map(recorded.cluster_replies?.map((row) => [row.id, row]));
  return (recorded.cluster_messages ?? [])
    .map((row) => {
      const payload = JSON.parse(String(row.payload));
      const reply = replies.get(row.last_reply_id);
      const clock = "wakeUp" in payload;
      if (clock) assert.equal(payload.wakeUp, row.deliver_at);
      return {
        key: row.message_id,
        shard: row.shard_id,
        address: [row.entity_type, row.entity_id, row.tag, row.kind],
        payload: clock ? { ...payload, wakeUp: "time" } : payload,
        headers: row.headers,
        processed: Number(row.processed),
        reply:
          reply === undefined
            ? null
            : JSON.parse(
                String(reply.payload).replaceAll(/"stack":"(?:[^"\\]|\\.)*"/g, '"stack":""'),
              ),
      };
    })
    .toSorted((a, b) => (String(a.key) < String(b.key) ? -1 : 1));
};

const at = (wait: string) => (run: WorkflowRun) => run.status === "waiting" && run.detail === wait;

it.effect("the engine's rows are the ones ortresd reads", () =>
  Effect.gen(function* () {
    const { database, failures, boot } = yield* server();
    yield* Ref.set(failures, 1);
    yield* boot(
      Effect.gen(function* () {
        const workflows = yield* Workflows.Workflows;
        const start = (mode: string) =>
          Effect.map(
            workflows.start("mover", { mode }, { idempotencyKey: mode }),
            ({ runId }) => runId,
          );
        yield* workflows.waitFor(yield* start("wait"), at("go"));
        const twice = yield* start("twice");
        yield* workflows.waitFor(twice, at("before"));
        yield* workflows.signal({ runId: twice, wait: "before" }, "on", { id: "twice-before" });
        yield* workflows.waitFor(twice, at("go"));
        yield* workflows.waitFor(yield* start("slept"), at("go"));
        yield* workflows.waitFor(yield* start("sleep"), at("sleep nap"));
        yield* workflows.waitFor(yield* start("fail"), (run) => run.status === "paused");
        // The replies of the last passes are written a moment after the rows they wait on.
        yield* Effect.sleep("5 seconds");
      }),
    );
    const rows = yield* Effect.provide(dump, database);
    if (!NodeFS.existsSync(fixture("node.json"))) {
      NodeFS.writeFileSync(fixture("node.json"), `${JSON.stringify(rows, null, 2)}\n`);
    }
    assert.deepStrictEqual(comparable(rows), comparable(readFixture("node.json")));
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);

/** A server that ortresd left with the runs of `journal.json`, and whose steps count on from there. */
const leftByOrtresd = Effect.fnUntraced(function* () {
  const rig = yield* server();
  yield* Ref.set(rig.counts, Object.fromEntries(MODES.map((mode) => [`${mode} first`, 1])));
  const left = readFixture("journal.json");
  yield* Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    yield* sql`
      CREATE TABLE workflow_engine_journal (
        run_id TEXT NOT NULL, kind TEXT NOT NULL, name TEXT NOT NULL, value_json TEXT NOT NULL,
        PRIMARY KEY (run_id, kind, name)
      )
    `;
    for (const [table, rows] of Object.entries(left)) {
      for (const row of rows) yield* sql`INSERT INTO ${sql(table)} ${sql.insert(row)}`;
    }
  }).pipe(Effect.provide(rig.database));
  const runs = new Map(
    (left.workflow_runs ?? []).map((row) => [row.idempotency_key, String(row.run_id)]),
  );
  const journal = Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    return yield* sql`SELECT run_id FROM workflow_engine_journal`;
  }).pipe(Effect.provide(rig.database));
  return { ...rig, journal, runOf: (mode: Mode) => runs.get(mode)! };
});

/** Lets a run that waits at `go` go on, to its end. */
const finish = Effect.fnUntraced(function* (mode: Mode, runId: string) {
  const workflows = yield* Workflows.Workflows;
  yield* workflows.signal({ runId, wait: "go" }, "on", { id: mode });
  const done = yield* workflows.waitFor(runId, (run) => run.status === "completed");
  assert.equal(done.result, 2, mode);
});

it.effect("the engine goes on with the runs of ortresd's journal, and no step runs twice", () =>
  Effect.gen(function* () {
    const { database, counts, boot, journal, runOf } = yield* leftByOrtresd();
    yield* boot(
      Effect.gen(function* () {
        const workflows = yield* Workflows.Workflows;
        yield* finish("wait", runOf("wait"));
        yield* finish("twice", runOf("twice"));
        yield* workflows.waitFor(runOf("slept"), at("go"));
        yield* Effect.sleep("5 seconds");
      }),
    );
    assert.deepStrictEqual(yield* journal, []);
    const moved = yield* Effect.provide(dump, database);
    if (!NodeFS.existsSync(fixture("moved.json"))) {
      NodeFS.writeFileSync(fixture("moved.json"), `${JSON.stringify(moved, null, 2)}\n`);
    }
    assert.deepStrictEqual(comparable(moved), comparable(readFixture("moved.json")));

    yield* boot(
      Effect.gen(function* () {
        const workflows = yield* Workflows.Workflows;
        yield* finish("slept", runOf("slept"));
        const failed = runOf("fail");
        yield* workflows.sweep;
        assert.equal((yield* workflows.get(failed)).run.status, "paused");
        assert.isUndefined((yield* Ref.get(counts))["fail breaks"]);
        yield* workflows.resume(failed);
        yield* workflows.waitFor(failed, at("go"));
        yield* finish("fail", failed);
        const asleep = runOf("sleep");
        assert.equal((yield* workflows.get(asleep)).run.status, "waiting");
        yield* TestClock.adjust("1 hour");
        const woke = yield* workflows.waitFor(asleep, (run) => run.status === "completed");
        assert.equal(woke.result, 2);
      }),
    );
    assert.deepStrictEqual(yield* Ref.get(counts), {
      ...Object.fromEntries(
        MODES.flatMap((mode) => [
          [`${mode} first`, 1],
          [`${mode} last`, 1],
        ]),
      ),
      "fail breaks": 1,
    });
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);

it.effect.each(["activity", "run"])("a damaged %s row of the journal pauses its run", (kind) =>
  Effect.gen(function* () {
    const { database, counts, boot, runOf } = yield* leftByOrtresd();
    const run = runOf("wait");
    const name = kind === "run" ? "" : "step/first";
    yield* Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      yield* sql`
        UPDATE workflow_engine_journal SET value_json = '{'
        WHERE run_id = ${run} AND kind = ${kind} AND name = ${name}
      `;
    }).pipe(Effect.provide(database));
    yield* boot(
      Effect.gen(function* () {
        const workflows = yield* Workflows.Workflows;
        yield* workflows.sweep;
        const paused = yield* workflows.waitFor(run, (found) => found.status === "paused");
        assert.include(paused.detail ?? "", "cannot be read");
        assert.equal((yield* Ref.get(counts))["wait first"], 1);
        // Another run is not held by it.
        yield* finish("twice", runOf("twice"));
        yield* workflows.resume(run);
        // Its wait is open since before, so the run waits on without saying so again.
        yield* workflows.signal({ runId: run, wait: "go" }, "on", { id: "wait" });
        yield* workflows.waitFor(run, (found) => found.status === "completed");
      }),
    );
    assert.equal((yield* Ref.get(counts))["wait first"], kind === "run" ? 1 : 2);
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);
