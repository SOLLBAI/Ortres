// @effect-diagnostics nodeBuiltinImport:off -- Reads recorded fixtures.
// ortresd moves unfinished runs between its own journal and the rows of Effect's engine when the
// owner of the threads changes (rust/crates/ortresd/src/workflows/workflow_engine/cluster_rows.rs).
// These two pin the format both sides rely on: `node.json` is what the engine wrote, `exported.json`
// is what ortresd makes of the same runs. Delete `node.json` to record it again.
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
        mode: Schema.Literals(["wait", "fail", "sleep", "slept", "twice"]),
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

it.effect("the engine goes on with runs as ortresd writes them, and no step runs twice", () =>
  Effect.gen(function* () {
    const { database, counts, boot } = yield* server();
    // What the steps returned before the move: a step that ran again would count up from here.
    yield* Ref.set(counts, {
      "wait first": 1,
      "slept first": 1,
      "twice first": 1,
      "sleep first": 1,
      "fail first": 1,
    });
    // The engine makes its tables when it is first built.
    yield* boot(Effect.void);
    const exported = readFixture("exported.json");
    yield* Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      for (const table of [...STORE, ...ENGINE]) {
        for (const row of exported[table] ?? [])
          yield* sql`INSERT INTO ${sql(table)} ${sql.insert(row)}`;
      }
    }).pipe(Effect.provide(database));
    yield* boot(
      Effect.gen(function* () {
        const workflows = yield* Workflows.Workflows;
        const runs = new Map(
          (exported.workflow_runs ?? []).map((row) => [row.idempotency_key, String(row.run_id)]),
        );
        const completed = Effect.fnUntraced(function* (mode: string) {
          const done = yield* workflows.waitFor(
            runs.get(mode)!,
            (run) => run.status === "completed",
          );
          assert.equal(done.result, 2, mode);
        });
        for (const mode of ["wait", "slept", "twice"]) {
          yield* workflows.signal({ runId: runs.get(mode)!, wait: "go" }, "on", { id: mode });
          yield* completed(mode);
        }
        const failed = runs.get("fail")!;
        yield* workflows.sweep;
        assert.equal((yield* workflows.get(failed)).run.status, "paused");
        assert.isUndefined((yield* Ref.get(counts))["fail breaks"]);
        yield* workflows.resume(failed);
        yield* workflows.waitFor(failed, at("go"));
        yield* workflows.signal({ runId: failed, wait: "go" }, "on", { id: "fail" });
        yield* completed("fail");
        const asleep = runs.get("sleep")!;
        assert.equal((yield* workflows.get(asleep)).run.status, "waiting");
        yield* TestClock.adjust("1 hour");
        yield* completed("sleep");
      }),
    );
    assert.deepStrictEqual(yield* Ref.get(counts), {
      "wait first": 1,
      "slept first": 1,
      "slept last": 1,
      "twice first": 1,
      "sleep first": 1,
      "fail first": 1,
      "fail breaks": 1,
      "wait last": 1,
      "twice last": 1,
      "fail last": 1,
      "sleep last": 1,
    });
  }).pipe(Effect.provide(NodeServices.layer), Effect.scoped),
);
