// Regenerates rust/fixtures/golden/thread_search/older_settled.json: builds a world through the
// real projection stores in a database made by the real migrations, then records the DDL, the
// rows, and the answers of `ThreadSearch.searchThreadsWithOlderSettledRows` (wired as in ws.ts)
// and `loadOlderSettledThreadsPage` (`orchestration.getOlderSettledThreads`).
//
// It runs against a checkout with node_modules without writing into it:
//   node --import ./older_settled_resolve.mts older_settled_generate.mts <checkout> <out.json>
// where older_settled_resolve.mts registers a resolve hook that resolves bare specifiers from
// <checkout>/apps/server. Format the output with `vp fmt` if you like; the Rust test parses it.
import * as fs from "node:fs";
import * as path from "node:path";
import { pathToFileURL } from "node:url";

const checkout = path.resolve(process.argv[2] ?? "");
const outFile = path.resolve(process.argv[3] ?? "older_settled.json");
const server = (file: string) =>
  import(pathToFileURL(path.join(checkout, "apps/server/src", file)).href);

const { OrchestrationV2OlderSettledThreadsPage, OrchestrationV2SearchThreadsResult } =
  await import("@ortres/contracts");
const DateTime = await import("effect/DateTime");
const Effect = await import("effect/Effect");
const Layer = await import("effect/Layer");
const Schema = await import("effect/Schema");
const SqlClient = await import("effect/sql/SqlClient");
const TestClock = await import("effect/testing/TestClock");
const SqlitePersistence = await server("persistence/Sqlite.ts");
const ProjectionStore = await server("orchestration-v2/ProjectionStore.ts");
const ProjectStore = await server("orchestration-v2/ProjectStore.ts");
const ThreadSearch = await server("orchestration-v2/ThreadSearch.ts");
const ShellStream = await server("orchestration-v2/ShellStream.ts");
const EventStore = await server("persistence/OrchestrationEventStore.ts");

type Any = Record<string, any>;

const T0 = Date.UTC(2026, 8, 27, 0, 0);
const NOW = T0 + 24 * 60 * 60_000;
const at = (minute: number) => DateTime.makeUnsafe(T0 + minute * 60_000);
const iso = (minute: number) => new Date(T0 + minute * 60_000).toISOString();
const BEFORE = iso(500);

const encodeSearch = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2SearchThreadsResult));
const encodePage = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2OlderSettledThreadsPage));

const createProject = (projectId: string, title: string) =>
  Effect.flatMap(ProjectStore.ProjectStoreV2, (projects: Any) =>
    projects.apply({
      sequence: 0,
      eventId: `created:${projectId}`,
      aggregateKind: "project",
      aggregateId: projectId,
      occurredAt: DateTime.formatIso(at(0)),
      commandId: null,
      causationEventId: null,
      correlationId: null,
      metadata: {},
      type: "project.created",
      payload: {
        projectId,
        title,
        workspaceRoot: `/work/${projectId}`,
        defaultModelSelection: null,
        scripts: [],
        createdAt: DateTime.formatIso(at(0)),
        updatedAt: DateTime.formatIso(at(0)),
      },
    }),
  );

const deleteProject = (projectId: string) =>
  Effect.flatMap(SqlClient.SqlClient, (sql: Any) =>
    sql`UPDATE projection_projects SET deleted_at = ${iso(2)} WHERE project_id = ${projectId}`,
  );

const prLink = (number: number, title: string, minute: number, extra: Any = {}) => ({
  host: "github.com",
  repository: "acme/app",
  number,
  url: `https://github.com/acme/app/pull/${number}`,
  source: "manual",
  linkedAt: iso(minute),
  snapshot: {
    state: "open",
    title,
    headBranch: `feature/${number}`,
    baseBranch: "main",
    isDraft: false,
    updatedAt: iso(minute),
    syncedAt: iso(minute),
  },
  stack: null,
  ...extra,
});

const threadEvent = (id: string, projectId: string, overrides: Any = {}) => ({
  id: `created:${id}`,
  type: "thread.created",
  threadId: id,
  providerInstanceId: "codex",
  occurredAt: at(0),
  payload: {
    createdBy: "user",
    creationSource: "web",
    id,
    projectId,
    title: id,
    providerInstanceId: "codex",
    modelSelection: { instanceId: "codex", model: "gpt-5" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    linkedPullRequest: null,
    branchPullRequest: null,
    activeProviderThreadId: null,
    lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: id },
    forkedFrom: null,
    createdAt: at(0),
    updatedAt: at(0),
    archivedAt: null,
    settledOverride: null,
    settledAt: null,
    lastVisitedAt: null,
    deletedAt: null,
    ...overrides,
  },
});

const settled = (minute: number) => ({ settledOverride: "settled", settledAt: at(minute) });

const messageEvent = (threadId: string, id: string, text: string, minute: number, role = "user") => ({
  id: `message:${id}`,
  type: "message.updated",
  threadId,
  providerInstanceId: "codex",
  occurredAt: at(minute),
  payload: {
    createdBy: role === "user" ? "user" : "agent",
    creationSource: role === "user" ? "web" : "provider",
    id,
    threadId,
    runId: null,
    nodeId: null,
    role,
    text,
    attachments: [],
    streaming: false,
    createdAt: at(minute),
    updatedAt: at(minute),
  },
});

const buildWorld = Effect.gen(function* () {
  const store: Any = yield* ProjectionStore.ProjectionStoreV2;
  const sql: Any = yield* SqlClient.SqlClient;
  const apply = (event: Any) => store.apply(event);
  yield* createProject("project:alpha", "Alpha app");
  yield* createProject("project:beta", "Beta tools");
  yield* createProject("project:gone", "Gone");

  // Title matches, settled before BEFORE: more than the 15 title rows.
  for (let index = 1; index <= 18; index++) {
    yield* apply(
      threadEvent(`thread:kestrel-${index}`, index % 3 === 0 ? "project:beta" : "project:alpha", {
        title: `Kestrel migration step ${index}`,
        createdAt: at(index),
        ...settled(10 + index),
      }),
    );
  }
  // A branch match, a pull request match, a project title match.
  yield* apply(
    threadEvent("thread:branch", "project:alpha", {
      title: "Unrelated chores",
      branch: "feature/falcon-cache",
      ...settled(40),
    }),
  );
  yield* apply(
    threadEvent("thread:pr", "project:beta", {
      title: "Review queue",
      pullRequests: [
        prLink(41, "Falcon telemetry", 30),
        prLink(42, "Dismissed falcon", 31, { source: "stack-dismissed" }),
      ],
      linkedPullRequest: {
        projectId: "project:beta",
        repository: "acme/app",
        number: 7,
        url: "https://github.com/acme/app/pull/7",
      },
      branchPullRequest: {
        projectId: "project:beta",
        repository: "acme/app",
        number: 8,
        url: "https://github.com/acme/app/pull/8",
      },
      ...settled(41),
    }),
  );
  yield* apply(
    threadEvent("thread:opened", "project:alpha", {
      title: "Weekly sync notes",
      opens: { openedAt: T0 + 60_000, score: 4, picks: [{ query: "falcon", at: T0 + 60_000 }] },
      ...settled(42),
    }),
  );
  // Excluded: settled after BEFORE, not settled, archived, subagent, side chat, deleted, in a
  // deleted project.
  yield* apply(threadEvent("thread:late", "project:alpha", { title: "Kestrel late", ...settled(900) }));
  yield* apply(
    threadEvent("thread:active", "project:alpha", {
      title: "Kestrel active",
      settledOverride: "active",
      settledAt: at(20),
    }),
  );
  yield* apply(threadEvent("thread:open", "project:alpha", { title: "Kestrel open" }));
  yield* apply(
    threadEvent("thread:archived", "project:alpha", {
      title: "Kestrel archived",
      archivedAt: at(50),
      ...settled(20),
    }),
  );
  yield* apply(
    threadEvent("thread:subagent", "project:alpha", {
      title: "Kestrel subagent",
      lineage: {
        parentThreadId: "thread:kestrel-1",
        relationshipToParent: "subagent",
        rootThreadId: "thread:kestrel-1",
      },
      ...settled(20),
    }),
  );
  yield* apply(
    threadEvent("thread:side", "project:alpha", {
      title: "Kestrel side chat",
      lineage: {
        parentThreadId: "thread:kestrel-1",
        relationshipToParent: "fork",
        rootThreadId: "thread:kestrel-1",
        sideChat: true,
      },
      ...settled(20),
    }),
  );
  yield* apply(
    threadEvent("thread:deleted", "project:alpha", {
      title: "Kestrel deleted",
      deletedAt: at(60),
      ...settled(20),
    }),
  );
  yield* apply(threadEvent("thread:gone", "project:gone", { title: "Kestrel gone", ...settled(20) }));
  yield* deleteProject("project:gone");

  // Message matches: seven older settled threads (more than the five message rows), one newer,
  // one unsettled, and one whose title also matches.
  for (let index = 1; index <= 7; index++) {
    const id = `thread:notes-${index}`;
    yield* apply(
      threadEvent(id, index % 2 === 0 ? "project:beta" : "project:alpha", {
        title: `Notes ${index}`,
        ...settled(60 + index),
      }),
    );
    yield* apply(messageEvent(id, `notes-${index}`, `we saw a kestrel near the barn ${index}`, 100 + index));
  }
  yield* apply(threadEvent("thread:notes-late", "project:alpha", { title: "Late notes", ...settled(800) }));
  yield* apply(messageEvent("thread:notes-late", "notes-late", "kestrel again, later", 120));
  yield* apply(threadEvent("thread:notes-open", "project:alpha", { title: "Open notes" }));
  yield* apply(messageEvent("thread:notes-open", "notes-open", "an open kestrel thread", 121));
  yield* apply(messageEvent("thread:kestrel-2", "kestrel-2-msg", "kestrel title thread message", 122));
  yield* apply(messageEvent("thread:branch", "branch-msg", "unrelated words", 123));

  // Application events, so the sequences are not zero.
  for (let index = 1; index <= 5; index++) {
    const thread = index % 2 === 0;
    yield* sql`INSERT INTO orchestration_events (event_id, aggregate_kind, stream_id, stream_version,
      event_type, occurred_at, command_id, causation_event_id, correlation_id, actor_kind, payload_json,
      metadata_json, application_event_version)
      VALUES (${`seq:${index}`}, ${thread ? "thread" : "project"}, ${`stream:${index}`}, ${index},
      ${"thread.meta-updated"}, ${iso(index)}, NULL, NULL, NULL, 'server', '{}', '{}', ${thread ? 2 : 1})`;
  }
});

const RELEVANT = (name: string) =>
  name === "projection_projects" ||
  name === "orchestration_events" ||
  name.startsWith("orchestration_v2_projection_") ||
  name === "orchestration_v2_message_search";

const dump = Effect.gen(function* () {
  const sql: Any = yield* SqlClient.SqlClient;
  const objects: Array<Any> = yield* sql`
    SELECT type, name, tbl_name, sql FROM sqlite_master
    WHERE sql IS NOT NULL AND type IN ('table', 'index', 'trigger')
    ORDER BY rowid`;
  const fts = (text: string) => /orchestration_v2_message_search/.test(text);
  const ddl = objects
    .filter((object) => RELEVANT(object.tbl_name))
    // Other triggers are left out: the rows already hold their effects.
    .filter((object) => object.type !== "trigger" || fts(object.sql))
    .map((object) => ({ sql: `${object.sql};`, fts: fts(object.sql) }));
  const rows: Array<Any> = [];
  for (const table of objects.filter(
    (object) =>
      object.type === "table" && RELEVANT(object.name) && !/CREATE VIRTUAL TABLE/i.test(object.sql),
  )) {
    const found: Array<Any> = yield* sql.unsafe(
      /WITHOUT ROWID/i.test(table.sql)
        ? `SELECT * FROM "${table.name}"`
        : `SELECT rowid AS rowid, * FROM "${table.name}" ORDER BY rowid`,
    );
    for (const row of found) {
      const columns = Object.keys(row);
      rows.push({ table: table.name, columns, values: columns.map((column) => row[column]) });
    }
  }
  return { ddl, rows };
});

const program = Effect.gen(function* () {
  yield* TestClock.setTime(NOW);
  yield* buildWorld;
  const { ddl, rows } = yield* dump;
  const sql: Any = yield* SqlClient.SqlClient;
  const search: Any = yield* ThreadSearch.ThreadSearch;
  const store: Any = yield* ProjectionStore.ProjectionStoreV2;
  const events: Any = yield* EventStore.OrchestrationEventStore;
  const readThreads = (threadIds: ReadonlyArray<string>) =>
    store.readShellSnapshot({ location: "active", threadIds });
  const cases: Array<Any> = [];
  const searchInputs: Array<Any> = [
    { query: "kestrel", olderSettledBefore: BEFORE },
    { query: "kestrel", olderSettledBefore: BEFORE, limit: 3 },
    { query: "kestrel", olderSettledBefore: BEFORE, titlesOnly: true },
    { query: "kestrel", olderSettledBefore: BEFORE, projectIds: ["project:beta"] },
    { query: "kestrel", olderSettledBefore: BEFORE, projectIds: [] },
    { query: "kestrel", olderSettledBefore: iso(15) },
    { query: "kestrel", olderSettledBefore: iso(1000) },
    { query: "kestrel migration 7", olderSettledBefore: BEFORE },
    { query: "falcon", olderSettledBefore: BEFORE },
    { query: "falcon", olderSettledBefore: BEFORE, environmentLabel: "Falcon box" },
    { query: "beebox", olderSettledBefore: BEFORE, environmentLabel: "BeeBox" },
    { query: "acme/app#41", olderSettledBefore: BEFORE },
    { query: "#8", olderSettledBefore: BEFORE },
    { query: "beta tools", olderSettledBefore: BEFORE },
    { query: "barn", olderSettledBefore: BEFORE },
    { query: "barn", olderSettledBefore: BEFORE, projectIds: ["project:alpha"] },
    { query: "barn", olderSettledBefore: BEFORE, titlesOnly: true },
    { query: "kestrl", olderSettledBefore: BEFORE },
    { query: "nothing here", olderSettledBefore: BEFORE },
    { query: "kestrel", projectIds: ["project:beta"], environmentLabel: "x" },
  ];
  for (const input of searchInputs) {
    const result = yield* ThreadSearch.searchThreadsWithOlderSettledRows({
      request: input,
      search: search.search,
      searchOlderSettled: search.searchOlderSettled,
      sql,
      readThreads,
      latestSequence: events.latestApplicationSequence,
    });
    cases.push({ method: "searchThreads", input, expected: JSON.stringify(encodeSearch(result)) });
  }
  const pageInputs: Array<Any> = [
    { before: { settledAt: BEFORE }, limit: 50 },
    { before: { settledAt: BEFORE }, limit: 4 },
    { before: { settledAt: iso(30), threadId: "thread:kestrel-9" }, limit: 5 },
    { before: { settledAt: BEFORE }, projectIds: ["project:beta"], limit: 10 },
    { before: { settledAt: BEFORE }, limit: 0 },
    { before: { settledAt: iso(5) }, limit: 10 },
  ];
  for (const input of pageInputs) {
    const page = yield* ShellStream.loadOlderSettledThreadsPage({
      sql,
      listThreads: store.listOlderSettledThreads(input),
      readThreads,
      latestSequence: events.latestApplicationSequence,
    });
    cases.push({
      method: "getOlderSettledThreads",
      input,
      expected: JSON.stringify(encodePage(page)),
    });
  }
  fs.writeFileSync(outFile, `${JSON.stringify({ now: NOW, ddl, rows, cases }, null, 2)}\n`);
});

const layer = Layer.mergeAll(
  ThreadSearch.layer,
  ProjectionStore.layer,
  ProjectStore.layer,
  EventStore.layer,
).pipe(Layer.provideMerge(SqlitePersistence.layerMemory));

Effect.runPromise(
  program.pipe(Effect.provide(Layer.merge(layer, TestClock.layer()))) as never,
).then(
  () => console.log("done", outFile),
  (error) => {
    console.error(error);
    process.exit(1);
  },
);
