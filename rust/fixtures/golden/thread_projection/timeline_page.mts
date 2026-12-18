// Regenerates the `timeline.sql` and `timeline_<case>.json` goldens of
// rust/fixtures/golden/thread_projection: builds a world through `ProjectionStoreV2.apply` in a
// database made by the real migrations, then records `ProjectionStoreV2.getTimelinePage(threadId,
// options)` for page walks and lookups (O49i, #3103).
// From a checkout with dependencies installed (`pnpm install` done), run:
//   node rust/fixtures/golden/thread_projection/timeline_page.mts
// and format the output with `vp fmt rust/fixtures/golden/thread_projection`.
// Set ORTRES_ROOT to read the sources of another checkout of the same commit, and pass an output
// directory as the first argument to write somewhere else. The clock is fixed, so the output only
// depends on the sources. `schema.sql` is the one `generate.mts` writes; this script checks that
// the migrations still give it.
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const FIXED_NOW = Date.parse("2026-02-01T00:00:00.000Z");
Date.now = () => FIXED_NOW;

const here = path.dirname(fileURLToPath(import.meta.url));
const root = process.env.ORTRES_ROOT ?? path.resolve(here, "../../../..");
const fromRoot = (p: string) => pathToFileURL(path.join(root, p)).href;
const effect = (module: string) => fromRoot(`apps/server/node_modules/effect/dist/${module}.js`);
const contracts = await import(fromRoot("packages/contracts/src/index.ts"));
const Effect = await import(effect("Effect"));
const Exit = await import(effect("Exit"));
const Cause = await import(effect("Cause"));
const Layer = await import(effect("Layer"));
const Schema = await import(effect("Schema"));
const SqlClient = await import(effect("sql/SqlClient"));
const SqlitePersistence = await import(fromRoot("apps/server/src/persistence/Sqlite.ts"));
const ProjectionStore = await import(
  fromRoot("apps/server/src/orchestration-v2/ProjectionStore.ts")
);

const outDir = process.argv[2] ?? here;
fs.mkdirSync(outDir, { recursive: true });

const decodeEvent = Schema.decodeUnknownSync(
  Schema.toCodecJson(contracts.OrchestrationV2DomainEvent),
);
const encodeProjectedItem = Schema.encodeSync(
  Schema.toCodecJson(contracts.OrchestrationV2ProjectedTurnItem),
);

type Any = Record<string, any>;

const goldenCases = (dir: string): Record<string, any> =>
  Object.fromEntries(
    JSON.parse(fs.readFileSync(path.join(here, "..", dir, "cases.json"), "utf8")).map(
      (entry: { name: string; payload: string }) => [entry.name, entry.payload],
    ),
  );
const minimalItems = goldenCases("turn_item_payload");
const minimalRecords = goldenCases("projection_run_payloads");
const minItem = (kind: string): Any => JSON.parse(minimalItems[`${kind}_min`]);
const min = (name: string): Any => JSON.parse(minimalRecords[`${name}_min`]);

const T0 = Date.parse("2026-01-01T00:00:00.000Z");
const iso = (minutes: number) => new Date(T0 + minutes * 60_000).toISOString();

const image = (id: string) => ({
  type: "image",
  id,
  name: "shot.png",
  mimeType: "image/png",
  sizeBytes: 10,
});
const file = (id: string) => ({
  type: "file",
  id,
  name: "notes.txt",
  mimeType: "text/plain",
  sizeBytes: 5,
  source: { _tag: "pasted-text" },
});

const world = (store: any) => {
  let eventCounter = 0;
  let clock = 0;
  const apply = (event: Any) => {
    const raw = { id: `event:${++eventCounter}`, occurredAt: iso(++clock), ...event };
    let decoded: unknown;
    try {
      decoded = decodeEvent(raw);
    } catch (error) {
      throw new Error(`${event.type} ${event.payload?.id}: ${error}`, { cause: error });
    }
    return store.apply(decoded);
  };
  const thread = (id: string, overrides: Any = {}) =>
    apply({
      type: "thread.created",
      threadId: id,
      payload: {
        createdBy: "user",
        creationSource: "web",
        id,
        projectId: "project:one",
        title: `Thread ${id}`,
        providerInstanceId: "codex",
        modelSelection: { instanceId: "codex", model: "gpt-5" },
        runtimeMode: "full-access",
        interactionMode: "default",
        branch: null,
        worktreePath: null,
        activeProviderThreadId: null,
        lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: id },
        forkedFrom: null,
        createdAt: iso(0),
        updatedAt: iso(0),
        archivedAt: null,
        settledOverride: null,
        settledAt: null,
        lastVisitedAt: null,
        deletedAt: null,
        ...overrides,
      },
    });
  const run = (threadId: string, id: string, ordinal: number, status: string, extra: Any = {}) =>
    apply({
      type: "run.created",
      threadId,
      runId: id,
      payload: {
        ...min("run"),
        id,
        threadId,
        ordinal,
        userMessageId: `message:${id}`,
        status,
        requestedAt: iso(ordinal),
        startedAt: status === "queued" ? null : iso(ordinal),
        completedAt: ["completed", "failed", "cancelled", "interrupted", "rolled_back"].includes(
          status,
        )
          ? iso(ordinal + 1)
          : null,
        ...extra,
      },
    });
  const attempt = (threadId: string, runId: string, id: string, ordinal: number, extra: Any) =>
    apply({
      type: "run-attempt.created",
      threadId,
      runId,
      payload: {
        ...min("run_attempt"),
        id,
        runId,
        attemptOrdinal: ordinal,
        rootNodeId: `node:${id}`,
        providerThreadId: `pt-${threadId}`,
        ...extra,
      },
    });
  const item = (
    threadId: string,
    runId: string | null,
    kind: string,
    id: string,
    ordinal: number,
    extra: Any = {},
  ) =>
    apply({
      type: "turn-item.updated",
      threadId,
      ...(runId === null ? {} : { runId }),
      payload: {
        ...minItem(kind),
        id,
        threadId,
        runId,
        nodeId: null,
        providerThreadId: null,
        providerTurnId: null,
        nativeItemRef: null,
        parentItemId: null,
        ordinal,
        status: "completed",
        title: null,
        startedAt: iso(ordinal),
        completedAt: iso(ordinal),
        updatedAt: iso(ordinal),
        ...extra,
      },
    });
  return { thread, run, attempt, item };
};

const runFork = (threadId: string, runId: string) => ({ type: "run", threadId, runId });

const buildTimelineWorld = (store: any) =>
  Effect.gen(function* () {
    const w = world(store);
    // tl: a thread that is not a run fork, read through `openLocalTimeline`. Rows of a
    // rolled-back run, a held queued turn and a replaced attempt's stop result are hidden; two
    // rows tie on their ordinal.
    yield* w.thread("tl", {});
    yield* w.run("tl", "run-t1", 1, "completed");
    yield* w.item("tl", "run-t1", "user_message", "item-tl-01", 1, {
      attachments: [image("att-tl-1"), file("att-tl-2")],
    });
    yield* w.item("tl", "run-t1", "reasoning", "item-tl-02", 2);
    yield* w.item("tl", "run-t1", "command_execution", "item-tl-03", 3);
    yield* w.item("tl", "run-t1", "assistant_message", "item-tl-04", 4);
    yield* w.run("tl", "run-t2", 2, "rolled_back");
    yield* w.item("tl", "run-t2", "user_message", "item-tl-05", 5, {
      attachments: [image("att-tl-hidden")],
    });
    yield* w.item("tl", "run-t2", "assistant_message", "item-tl-06", 6);
    yield* w.run("tl", "run-t3", 3, "completed");
    yield* w.attempt("tl", "run-t3", "attempt-t3a", 1, { status: "superseded" });
    yield* w.attempt("tl", "run-t3", "attempt-t3b", 2, { status: "completed" });
    yield* w.item("tl", "run-t3", "user_message", "item-tl-07", 7);
    yield* w.item("tl", "run-t3", "run_interrupt_result", "item-tl-08", 8, {
      nodeId: "node:attempt-t3a",
    });
    yield* w.item("tl", "run-t3", "proposed_plan", "item-tl-09", 9);
    // Same ordinal, written later, sorts first by id.
    yield* w.item("tl", "run-t3", "file_change", "item-tl-10b", 10);
    yield* w.item("tl", "run-t3", "assistant_message", "item-tl-10a", 10);
    yield* w.item("tl", null, "system_notice", "item-tl-11", 11);
    yield* w.run("tl", "run-t4", 4, "queued");
    yield* w.item("tl", "run-t4", "user_message", "item-tl-12", 12, {
      inputIntent: "queued_turn",
    });
    yield* w.run("tl", "run-t5", 5, "running");
    yield* w.item("tl", "run-t5", "user_message", "item-tl-13", 13, {
      attachments: [file("att-tl-3")],
    });
    yield* w.item("tl", "run-t5", "web_search", "item-tl-14", 14);
    yield* w.item("tl", "run-t5", "assistant_message", "item-tl-15", 15);
    yield* w.item("tl", "run-t5", "dynamic_tool", "item-tl-16", 16);
    yield* w.item("tl", "run-t5", "assistant_message", "item-tl-17", 17);

    // ts -> tf1 -> tf2: a two-level run fork, read from the full index.
    yield* w.thread("ts", {});
    yield* w.run("ts", "run-s1", 1, "completed");
    yield* w.item("ts", "run-s1", "user_message", "item-ts-1", 1, {
      attachments: [image("att-ts-1")],
    });
    yield* w.item("ts", "run-s1", "command_execution", "item-ts-2", 2);
    yield* w.item("ts", "run-s1", "assistant_message", "item-ts-3", 3);
    yield* w.run("ts", "run-s2", 2, "completed");
    yield* w.item("ts", "run-s2", "user_message", "item-ts-4", 4);
    yield* w.item("ts", "run-s2", "assistant_message", "item-ts-5", 5);
    // After the fork run: not inherited.
    yield* w.run("ts", "run-s3", 3, "completed");
    yield* w.item("ts", "run-s3", "user_message", "item-ts-6", 6, {
      attachments: [image("att-ts-late")],
    });
    yield* w.thread("tf1", {
      createdAt: iso(10),
      forkedFrom: runFork("ts", "run-s2"),
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "ts" },
    });
    yield* w.run("tf1", "run-f1a", 1, "completed");
    yield* w.item("tf1", "run-f1a", "user_message", "item-tf1-1", 1, {
      attachments: [file("att-tf1-1")],
    });
    yield* w.item("tf1", "run-f1a", "reasoning", "item-tf1-2", 2);
    yield* w.item("tf1", "run-f1a", "assistant_message", "item-tf1-3", 3);
    yield* w.thread("tf2", {
      createdAt: iso(12),
      forkedFrom: runFork("tf1", "run-f1a"),
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "ts" },
    });
    yield* w.run("tf2", "run-f2a", 1, "running");
    yield* w.item("tf2", "run-f2a", "user_message", "item-tf2-1", 1, {
      attachments: [image("att-tf2-1")],
    });
    yield* w.item("tf2", "run-f2a", "proposed_plan", "item-tf2-2", 2);
    yield* w.item("tf2", "run-f2a", "assistant_message", "item-tf2-3", 3);

    // tbroken: a row Node's decode rejects fails only the pages that hold it.
    yield* w.thread("tbroken", {});
    yield* w.run("tbroken", "run-b1", 1, "completed");
    yield* w.item("tbroken", "run-b1", "user_message", "item-tb-1", 1);
    yield* w.item("tbroken", "run-b1", "assistant_message", "item-tb-2", 2);
    yield* w.item("tbroken", "run-b1", "assistant_message", "item-tb-3", 3);
    // tfmissing: a run fork whose source is not stored.
    yield* w.thread("tfmissing", { forkedFrom: runFork("nosuch", "run-n") });
    const sql = yield* SqlClient.SqlClient;
    yield* sql`UPDATE orchestration_v2_projection_turn_items
      SET payload_json = json_set(payload_json, '$.status', 'no_such_status')
      WHERE turn_item_id = 'item-tb-3'`;
  });

const quote = (value: unknown): string => {
  if (value === null || value === undefined) return "NULL";
  if (typeof value === "number" || typeof value === "bigint") return String(value);
  if (value instanceof Uint8Array) return `X'${Buffer.from(value).toString("hex")}'`;
  return `'${String(value).replaceAll("'", "''")}'`;
};

// The same dump as `generate.mts`.
const dumpDatabase = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const objects: Array<{ type: string; name: string; tbl_name: string; sql: string }> = yield* sql`
    SELECT type, name, tbl_name, sql FROM sqlite_master
    WHERE sql IS NOT NULL AND type IN ('table', 'index')
      AND (tbl_name LIKE 'orchestration_v2_projection_%' OR tbl_name = 'orchestration_events')
    ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, rowid`;
  const virtualNames = objects
    .filter((object) => /CREATE VIRTUAL TABLE/i.test(object.sql))
    .map((object) => object.name);
  const shadow = (name: string) => virtualNames.some((v) => name.startsWith(`${v}_`));
  const kept = objects.filter(
    (object) => !/CREATE VIRTUAL TABLE/i.test(object.sql) && !shadow(object.tbl_name),
  );
  const ddl = kept.map((object) => `${object.sql};`).join("\n");
  const inserts: Array<string> = [];
  const tables = kept.filter(
    (object) => object.type === "table" && object.name !== "orchestration_v2_projection_metadata",
  );
  for (const table of tables) {
    const rows: Array<Record<string, unknown>> = yield* sql.unsafe(`SELECT * FROM "${table.name}"`);
    for (const row of rows) {
      const columns = Object.keys(row);
      inserts.push(
        `INSERT INTO ${table.name} (${columns.join(", ")}) VALUES (${columns
          .map((column) => quote(row[column]))
          .join(", ")});`,
      );
    }
  }
  return { ddl, data: inserts.join("\n") };
});

type Options = {
  afterPosition?: number;
  beforePosition?: number;
  itemId?: string;
  attachmentId?: string;
  view?: "messages" | "activity";
  limit: number;
};

// JSON has no Infinity: `beforePosition: Infinity`, as the orchestrator MCP passes it, is written
// as the string "Infinity".
const optionsJson = (options: Options) =>
  options.beforePosition === Number.POSITIVE_INFINITY
    ? { ...options, beforePosition: "Infinity" }
    : options;

const readPage = (store: any, threadId: string, options: Options) =>
  Effect.gen(function* () {
    const exit = yield* Effect.exit(store.getTimelinePage(threadId, options));
    if (Exit.isSuccess(exit)) {
      const page = exit.value as Any;
      return {
        items: page.items.map((row: unknown) => encodeProjectedItem(row)),
        totalItems: page.totalItems,
        hasMore: page.hasMore,
        hasEarlier: page.hasEarlier,
      };
    }
    const error = Cause.squash(exit.cause) as Any;
    if (
      error?._tag !== "ProjectionStoreThreadNotFoundError" &&
      error?._tag !== "ProjectionStoreReadError"
    ) {
      return yield* Effect.die(error);
    }
    return { error: error._tag, threadId: error.threadId };
  });

// Pages until none is left: forward from the start with `afterPosition`, or backward from the
// newest with `beforePosition`, each from the edge of the page before.
const walk = (
  store: any,
  threadId: string,
  direction: "forward" | "backward",
  limit: number,
  view?: "messages" | "activity",
) =>
  Effect.gen(function* () {
    const steps: Array<Any> = [];
    let options: Options = {
      ...(direction === "backward" ? { beforePosition: Number.POSITIVE_INFINITY } : {}),
      limit,
      ...(view === undefined ? {} : { view }),
    };
    for (let step = 0; step < 100; step++) {
      const result = yield* readPage(store, threadId, options);
      steps.push({ options: optionsJson(options), result });
      if (result.error !== undefined || result.items.length === 0) break;
      if (direction === "forward") {
        if (!result.hasMore) break;
        options = { ...options, afterPosition: result.items.at(-1).position };
      } else {
        if (!result.hasEarlier) break;
        options = { ...options, beforePosition: result.items[0].position };
      }
    }
    return steps;
  });

const singles = (store: any, threadId: string, list: ReadonlyArray<Options>) =>
  Effect.forEach(list, (options) =>
    readPage(store, threadId, options).pipe(
      Effect.map((result) => ({ options: optionsJson(options), result })),
    ),
  );

const write = (name: string, value: unknown) =>
  fs.writeFileSync(path.join(outDir, `timeline_${name}.json`), `${JSON.stringify(value)}\n`);

const walks = (store: any, caseName: string, threadId: string) =>
  Effect.gen(function* () {
    const out: Record<string, unknown> = {};
    for (const view of [undefined, "activity"] as const) {
      for (const limit of [1, 3, 7]) {
        for (const direction of ["forward", "backward"] as const) {
          const name = `${caseName}_${direction}_${view ?? "messages"}_${limit}`;
          out[name] = yield* walk(store, threadId, direction, limit, view);
        }
      }
    }
    return out;
  });

const plainBounds: ReadonlyArray<Options> = [
  { afterPosition: 2, beforePosition: 12, limit: 3 },
  { afterPosition: 2, beforePosition: 12, limit: 3, view: "activity" },
  { afterPosition: 2, beforePosition: 6, limit: 10 },
  { afterPosition: 5, limit: 0 },
  { beforePosition: 9, limit: 0, view: "activity" },
  { afterPosition: -5, limit: 2 },
  { beforePosition: -3, limit: 2 },
  { afterPosition: 40, limit: 2 },
  { beforePosition: 40, limit: 2, view: "activity" },
  { afterPosition: 100, beforePosition: 3, limit: 2 },
];
const plainItem: ReadonlyArray<Options> = [
  { itemId: "item-tl-10a", limit: 1 },
  { itemId: "item-tl-03", limit: 1, view: "messages" },
  { itemId: "item-tl-07", limit: 0 },
  { itemId: "item-tl-13", afterPosition: 20, beforePosition: 1, limit: 5 },
  // Hidden rows: a rolled-back run, a held queued turn, a replaced attempt's stop result.
  { itemId: "item-tl-05", limit: 1 },
  { itemId: "item-tl-12", limit: 1 },
  { itemId: "item-tl-08", limit: 1 },
  { itemId: "item-missing", limit: 1 },
  // Another thread's row.
  { itemId: "item-ts-1", limit: 1 },
];

const program = Effect.gen(function* () {
  const store = yield* ProjectionStore.ProjectionStoreV2;
  yield* buildTimelineWorld(store);
  const { ddl, data } = yield* dumpDatabase;
  const schema = fs.readFileSync(path.join(here, "schema.sql"), "utf8");
  if (schema !== `${ddl}\n`) throw new Error("schema.sql is stale: run generate.mts first");
  fs.writeFileSync(path.join(outDir, "timeline.sql"), `${data}\n`);

  // Pages of `tl` come from `openLocalTimeline` while no full index of the thread is cached, so
  // its walks and bounded reads run before anything reads the full index.
  const local = yield* walks(store, "plain", "tl");
  for (const [name, steps] of Object.entries(local)) write(name, steps);
  write("plain_bounds", yield* singles(store, "tl", plainBounds));
  write("plain_item", yield* singles(store, "tl", plainItem));
  write(
    "broken",
    yield* singles(store, "tbroken", [
      { limit: 2 },
      { limit: 3 },
      { beforePosition: Number.POSITIVE_INFINITY, limit: 1 },
      { itemId: "item-tb-3", limit: 1 },
    ]),
  );
  write(
    "missing",
    yield* singles(store, "nosuch-thread", [{ limit: 2 }, { attachmentId: "att-tl-1", limit: 1 }]),
  );
  write("fork_source_missing", yield* singles(store, "tfmissing", [{ limit: 2 }]));

  // Run forks always read the full index.
  for (const [name, steps] of Object.entries(yield* walks(store, "fork", "tf2")))
    write(name, steps);
  write(
    "fork_item",
    yield* singles(store, "tf2", [
      { itemId: "item-tf2-3", limit: 1 },
      // Inherited from the source, and from the source's source.
      { itemId: "item-tf1-3", limit: 1 },
      { itemId: "item-ts-2", limit: 1 },
      { itemId: "turn-item:fork:tf2", limit: 1 },
      { itemId: "turn-item:fork:tf1", limit: 1 },
      // After the fork run, and nowhere.
      { itemId: "item-ts-6", limit: 1 },
      { itemId: "item-missing", limit: 1 },
      { itemId: "item-ts-4", limit: 0 },
      { itemId: "item-ts-4", afterPosition: 3, beforePosition: 7, limit: 2 },
    ]),
  );
  write(
    "fork_attachment",
    yield* singles(store, "tf2", [
      { attachmentId: "att-tf2-1", limit: 1 },
      { attachmentId: "att-tf1-1", limit: 1 },
      { attachmentId: "att-ts-1", limit: 1 },
      { attachmentId: "att-ts-late", limit: 1 },
      { attachmentId: "att-missing", limit: 1 },
      { attachmentId: "att-ts-1", limit: 0 },
      { attachmentId: "att-ts-1", afterPosition: 0, limit: 1 },
      { attachmentId: "att-tf1-1", beforePosition: Number.POSITIVE_INFINITY, limit: 1 },
      { attachmentId: "att-tf2-1", view: "activity", limit: 3 },
      { attachmentId: "att-ts-1", itemId: "item-ts-1", limit: 1 },
      { attachmentId: "att-ts-1", itemId: "item-ts-2", limit: 1 },
    ]),
  );
  // Attachment lookups read the full index, which stays cached for `tl` from here on.
  write(
    "plain_attachment",
    yield* singles(store, "tl", [
      { attachmentId: "att-tl-1", limit: 1 },
      { attachmentId: "att-tl-2", limit: 1 },
      { attachmentId: "att-tl-3", limit: 1, view: "activity" },
      { attachmentId: "att-tl-hidden", limit: 1 },
      { attachmentId: "att-ts-1", limit: 1 },
      { attachmentId: "att-missing", limit: 1 },
      { attachmentId: "att-tl-3", beforePosition: 10, limit: 1 },
      { attachmentId: "att-tl-3", afterPosition: 2, beforePosition: 30, limit: 1 },
    ]),
  );
  // The full index answers every page of `tl` the window answered, the same way.
  const whole = yield* walks(store, "plain", "tl");
  for (const [name, steps] of Object.entries(whole)) {
    if (JSON.stringify(steps) !== JSON.stringify(local[name]))
      throw new Error(`${name}: the full index pages differently`);
  }
  for (const [name, list] of [
    ["plain_bounds", plainBounds],
    ["plain_item", plainItem],
  ] as const) {
    const again = yield* singles(store, "tl", list);
    const before = JSON.parse(fs.readFileSync(path.join(outDir, `timeline_${name}.json`), "utf8"));
    again.forEach((step: Any, index: number) => {
      if (JSON.stringify(step) !== JSON.stringify(before[index]))
        console.log(`${name}[${index}]: the full index gives ${JSON.stringify(step.result)}`);
    });
  }
}).pipe(
  Effect.provide(ProjectionStore.layer.pipe(Layer.provideMerge(SqlitePersistence.layerMemory))),
);

Effect.runPromise(program).then(
  () => console.log("done", outDir),
  (error: unknown) => {
    console.error(error);
    process.exit(1);
  },
);
