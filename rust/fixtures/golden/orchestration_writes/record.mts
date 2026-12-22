// Runs Node's real EventSink and EffectOutbox on fresh in-memory databases made by Node's
// migrations, and records every operation, its result and every row it changed. From a checkout
// with dependencies installed, run:
//   node rust/fixtures/golden/orchestration_writes/record.mts
// `--full <file>` also writes the changes with every cell in full, for reading a mismatch.
import * as crypto from "node:crypto";
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { makeSampler } from "./samples.mts";
import { makeScenarios } from "./scenarios.mts";

type Any = any;
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../..");
const fromRoot = (file: string) => import(pathToFileURL(path.join(root, file)).href);
const effect = (module: string) => fromRoot(`apps/server/node_modules/effect/dist/${module}.js`);
const v2 = (module: string) => fromRoot(`apps/server/src/orchestration-v2/${module}.ts`);

const Clock = await effect("Clock");
const DateTime = await effect("DateTime");
const Effect = await effect("Effect");
const Exit = await effect("Exit");
const Layer = await effect("Layer");
const Option = await effect("Option");
const References = await effect("References");
const Schema = await effect("Schema");
const Stream = await effect("Stream");
const SqlClient = await fromRoot("apps/server/node_modules/effect/dist/sql/SqlClient.js");
const contracts = await fromRoot("packages/contracts/src/index.ts");
const Sqlite = await fromRoot("apps/server/src/persistence/Sqlite.ts");
const CommandReceiptStore = await v2("CommandReceiptStore");
const EffectOutbox = await v2("EffectOutbox");
const EventSink = await v2("EventSink");
const EventStore = await v2("EventStore");
const ProjectStore = await v2("ProjectStore");
const ProjectionStore = await v2("ProjectionStore");
const ThreadViewers = await v2("ThreadViewers");
const TurnItemPositionStore = await v2("TurnItemPositionStore");

const fullPath = process.argv[2] === "--full" ? process.argv[3] : undefined;

// The trigram index's own b-tree pages depend on the SQLite version, so the test reads the text
// each document is indexed under (`message_search_index` below) instead of these two tables.
const UNCOMPARED_TABLES = [
  "orchestration_v2_message_search_data",
  "orchestration_v2_message_search_idx",
];
const START = Date.parse("2026-05-01T00:00:00.000Z");
let now = START;
const defaultClock = Effect.runSync(Clock.clockWith((clock: Any) => Effect.succeed(clock)));
const clock = Object.create(defaultClock, {
  currentTimeMillisUnsafe: { value: () => now },
  currentTimeMillis: { value: Effect.sync(() => now) },
});

const storesLayer = Layer.mergeAll(
  CommandReceiptStore.layer,
  EffectOutbox.layer,
  EventStore.layer,
  ProjectStore.layer,
  ProjectionStore.layer,
  ThreadViewers.layer,
  TurnItemPositionStore.layer,
);
const layer = EventSink.layerFromStores.pipe(
  Layer.provideMerge(storesLayer),
  Layer.provideMerge(Sqlite.layerMemory),
);

const decodeEvent = Schema.decodeUnknownSync(contracts.OrchestrationV2DomainEventJson);
const decodeRequest = Schema.decodeUnknownSync(EffectOutbox.OrchestrationEffectRequestV2);
const decodeProjectEvent = Schema.decodeUnknownSync(contracts.ApplicationProjectEvent);
const date = (iso: string) => DateTime.makeUnsafe(iso);
const events = (input: Any) => ({ ...input, events: input.events.map(decodeEvent) });
const pending = (pendingEffect: Any) => ({
  ...pendingEffect,
  request: decodeRequest(pendingEffect.request),
  ...(pendingEffect.availableAt === undefined
    ? {}
    : { availableAt: date(pendingEffect.availableAt) }),
});
const withEffects = (input: Any) => ({
  ...events(input),
  ...(input.effects === undefined ? {} : { effects: input.effects.map(pending) }),
});
const sequences = (stored: ReadonlyArray<Any>) => stored.map(({ sequence }) => sequence);
const conditional = (result: Any) => ({
  committed: result.committed,
  sequences: sequences(result.storedEvents),
});
const projectEvent = (event: Any) => {
  const { sequence: _, ...unsequenced } = decodeProjectEvent({ ...event, sequence: 0 });
  return unsequenced;
};

const perform = (sink: Any, outbox: Any, operation: Any): Any => {
  const { input } = operation;
  switch (operation.op) {
    case "write":
      return Effect.map(sink.write(events(input)), sequences);
    case "writeWithEffects":
      return Effect.map(sink.writeWithEffects(withEffects(input)), sequences);
    case "writeIfRunCurrent":
      return Effect.map(sink.writeIfRunCurrent(withEffects(input)), conditional);
    case "writeIfProviderThreadOwner":
      return Effect.map(sink.writeIfProviderThreadOwner(events(input)), conditional);
    case "writeIfProviderThreadUnchanged":
      return Effect.map(
        sink.writeIfProviderThreadUnchanged({
          ...events(input),
          expected: Schema.decodeUnknownSync(contracts.OrchestrationV2ProviderThreadJson)(
            input.expected,
          ),
        }),
        conditional,
      );
    case "writeIfTurnItemUnchanged":
      return Effect.map(
        sink.writeIfTurnItemUnchanged({
          ...events(input),
          expected: Schema.decodeUnknownSync(contracts.OrchestrationV2TurnItemJson)(input.expected),
        }),
        conditional,
      );
    case "writeIfSubagentUnchanged":
      return Effect.map(
        sink.writeIfSubagentUnchanged({
          ...events(input),
          expected: Schema.decodeUnknownSync(contracts.OrchestrationV2SubagentJson)(input.expected),
        }),
        conditional,
      );
    case "commitCommand":
      return Effect.map(
        sink.commitCommand({ ...withEffects(input), acceptedAt: date(input.acceptedAt) }),
        (result: Any) => ({
          receipt: result.receipt,
          committed: result.committed,
          cancelledEffectCount: result.cancelledEffectCount,
          sequences: sequences(result.storedEvents),
        }),
      );
    case "commitRejectedCommand":
      return sink.commitRejectedCommand({ ...input, rejectedAt: date(input.rejectedAt) });
    case "commitProjectCommand":
      return sink.commitProjectCommand({
        ...input,
        acceptedAt: date(input.acceptedAt),
        event: projectEvent(input.event),
      });
    case "commitRejectedProjectCommand":
      return sink.commitRejectedProjectCommand({ ...input, rejectedAt: date(input.rejectedAt) });
    case "providerBatch":
      return sink.withProviderBatch(
        Effect.gen(function* () {
          const results: Array<unknown> = [];
          for (const inner of input.operations) results.push(yield* perform(sink, outbox, inner));
          if (input.fail === true) return yield* Effect.fail(new Error("the batch fails"));
          return results;
        }),
      );
    case "consume":
      return Effect.as(
        sink.consumeProviderEvents(
          // The coordinator reads provider events, which name their entity instead of a payload.
          Stream.fromIterable(
            input.events.map(decodeEvent).map((event: Any) => ({
              type: event.type,
              [event.type.split(".")[0]]: event.payload,
              event,
            })),
          ),
          ({ event }: Any) =>
            sink
              .write({ events: [event] })
              .pipe(
                Effect.andThen(
                  event.id === input.failAfterEvent
                    ? Effect.fail(new Error("the snapshot fails"))
                    : Effect.void,
                ),
              ),
          Effect.succeed(true),
          Effect.succeed(true),
        ),
        null,
      );
    case "advanceClock":
      return Effect.sync(() => {
        now += input.millis;
        return null;
      });
    case "enqueue":
      return Effect.as(outbox.enqueue(input.effects.map(pending)), null);
    case "get":
      return Effect.map(outbox.get(input.effectId), Option.getOrNull);
    case "listByCommandId":
      return outbox.listByCommandId(input.commandId);
    case "firstSteer":
      return Effect.map(outbox.firstSteer(input.threadId, input.messageId), Option.getOrNull);
    case "claimNext":
      return Effect.map(outbox.claimNext(input), Option.getOrNull);
    case "nextClaimableAt":
      return Effect.map(outbox.nextClaimableAt(input), Option.getOrNull);
    case "succeed":
      return outbox.succeed(input);
    case "retry":
      return outbox.retry(input);
    case "fail":
      return outbox.fail(input);
    case "cancelUnsettled":
      return outbox.cancelUnsettled(input);
    case "reconcileAfterProcessLoss":
      return outbox.reconcileAfterProcessLoss;
    case "pruneSettled":
      return outbox.pruneSettled;
    default:
      throw new Error(`unknown operation ${operation.op}`);
  }
};

const cell = (value: string) =>
  value.length <= 80 ? value : `sha256:${crypto.createHash("sha256").update(value).digest("hex")}`;

type Rows = Map<string, ReadonlyArray<string>>;
const makeDump = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const tables = (yield* sql.unsafe(
    "SELECT name FROM sqlite_schema WHERE type = 'table' AND sql NOT LIKE 'CREATE VIRTUAL%' ORDER BY rowid",
  ))
    .map(({ name }: Any) => name as string)
    .filter((name: string) => !UNCOMPARED_TABLES.includes(name));
  const queries: Array<{ table: string; query: string }> = [];
  for (const table of tables) {
    const info = yield* sql.unsafe(
      `SELECT name, pk FROM pragma_table_info('${table}') ORDER BY cid`,
    );
    const [{ wr }] = yield* sql.unsafe(`SELECT wr FROM pragma_table_list('${table}')`);
    const key =
      wr === 1
        ? info
            .filter(({ pk }: Any) => pk > 0)
            .map(({ name }: Any) => `quote("${name}")`)
            .join(" || ',' || ")
        : "rowid";
    queries.push({
      table,
      query: `SELECT CAST(${key} AS TEXT) AS k, json_array(${info.map(({ name }: Any) => `quote("${name}")`).join(", ")}) AS cells FROM "${table}"`,
    });
  }
  yield* sql.unsafe(
    "CREATE VIRTUAL TABLE temp.message_search_vocabulary USING fts5vocab(main, orchestration_v2_message_search, instance)",
  );
  const dump: Any = Effect.gen(function* () {
    const result = new Map<string, Rows>();
    for (const { table, query } of queries) {
      const rows = yield* sql.unsafe(query);
      result.set(table, new Map(rows.map(({ k, cells }: Any) => [k, JSON.parse(cells)])));
    }
    const terms = yield* sql.unsafe(
      "SELECT doc, term FROM temp.message_search_vocabulary ORDER BY doc, offset",
    );
    const documents = new Map<string, Array<string>>();
    for (const { doc, term } of terms)
      documents.set(String(doc), [...(documents.get(String(doc)) ?? []), term]);
    result.set(
      "message_search_index",
      new Map([...documents].map(([doc, found]) => [doc, [found.join("|")]])),
    );
    return result;
  });
  return { sql, dump };
});

const changesBetween = (before: Map<string, Rows>, after: Map<string, Rows>, full: boolean) => {
  const changes: Record<string, Record<string, ReadonlyArray<string> | null>> = {};
  for (const [table, rows] of after) {
    const previous = before.get(table) ?? new Map();
    const changed: Record<string, ReadonlyArray<string> | null> = {};
    for (const [key, cells] of rows)
      if (JSON.stringify(previous.get(key)) !== JSON.stringify(cells))
        changed[key] = full ? cells : cells.map(cell);
    for (const key of previous.keys()) if (!rows.has(key)) changed[key] = null;
    if (Object.keys(changed).length > 0) changes[table] = changed;
  }
  return changes;
};

// Most sample payloads differ from another one in a field or two, so only those are written out.
const bases: Array<Any> = [];
const shorten = (_: string, value: Any) => {
  if (typeof value?.occurredAt !== "string" || typeof value.payload !== "object") return value;
  const { payload } = value;
  const same = (one: Any, other: Any) => JSON.stringify(one) === JSON.stringify(other);
  for (const [index, base] of bases.entries()) {
    if (!same(Object.keys(base), Object.keys(payload))) continue;
    const changed = Object.entries(payload).filter(([key, field]) => !same(field, base[key]));
    if (changed.length * 3 > Object.keys(base).length) continue;
    return { ...value, payload: { base: index, changed: Object.fromEntries(changed) } };
  }
  bases.push(payload);
  return { ...value, payload: { base: bases.length - 1, changed: {} } };
};

const scenarios = makeScenarios({
  contracts,
  effectRequests: EffectOutbox.OrchestrationEffectRequestV2,
  sampler: (named: Record<string, Any>) => makeSampler(Schema, Exit, named),
});
let schema: Any;
const lines: Array<string> = [];
const fullLines: Array<string> = [];
for (const [name, operations] of Object.entries(scenarios)) {
  now = START;
  await Effect.runPromise(
    Effect.gen(function* () {
      const sink = yield* EventSink.EventSinkV2;
      const outbox = yield* EffectOutbox.EffectOutboxV2;
      const { sql, dump } = yield* makeDump;
      // The migrations stamp these with the real time before anything recorded here runs.
      yield* sql.unsafe("UPDATE effect_sql_migrations SET created_at = '2026-05-01 00:00:00'");
      yield* sql.unsafe(
        "UPDATE orchestration_v2_projection_metadata SET updated_at = '2026-05-01T00:00:00.000Z'",
      );
      let before = yield* dump;
      schema ??= {
        statements: (yield* sql.unsafe(
          `SELECT sql FROM sqlite_schema
           WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
             AND name NOT GLOB 'orchestration_v2_message_search_*' OR type = 'trigger'
           ORDER BY type = 'trigger', type = 'index', rowid`,
        )).map((row: Any) => row.sql),
        uncompared: UNCOMPARED_TABLES,
        rows: changesBetween(new Map(), before, true),
      };
      lines.push(JSON.stringify({ scenario: name }));
      for (const operation of operations) {
        const exit = yield* Effect.exit(perform(sink, outbox, operation));
        const after = yield* dump;
        const outcome = Exit.isSuccess(exit) ? { result: exit.value } : { failed: true };
        if (!Exit.isSuccess(exit) && operation.fails !== true)
          console.log(name, JSON.stringify(operation).slice(0, 300), String(exit.cause));
        if (Exit.isSuccess(exit) && operation.fails === true)
          throw new Error(`${name}: expected a failure of ${JSON.stringify(operation)}`);
        const { fails: _, ...recorded } = operation;
        lines.push(
          JSON.stringify(
            { ...recorded, ...outcome, changes: changesBetween(before, after, false) },
            shorten,
          ),
        );
        if (fullPath !== undefined)
          fullLines.push(
            JSON.stringify({
              ...recorded,
              ...outcome,
              changes: changesBetween(before, after, true),
            }),
          );
        before = after;
      }
    }).pipe(
      Effect.provide(layer),
      Effect.provideService(Clock.Clock, clock),
      Effect.provideService(References.MinimumLogLevel, "None"),
      Effect.scoped,
    ),
  );
  console.log(name, operations.length);
}
lines.unshift(...bases.map((payload, base) => JSON.stringify({ base, payload })));
fs.writeFileSync(path.join(here, "schema.json"), `${JSON.stringify(schema, null, 2)}\n`);
fs.writeFileSync(path.join(here, "operations.jsonl"), `${lines.join("\n")}\n`);
if (fullPath !== undefined) fs.writeFileSync(fullPath, `${fullLines.join("\n")}\n`);
