// Runs `getLimitRecoveryCandidates` and `getLimitRecoveryWakeAt` of Node's real ProjectionStore on
// an in-memory database after each change of its rows, and records the changes with the answers.
// From a checkout with dependencies installed, run:
//   node rust/fixtures/golden/limit_recovery/record.mts
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

type Any = any;
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../..");
const fromRoot = (file: string) => import(pathToFileURL(path.join(root, file)).href);
const effect = (module: string) => fromRoot(`apps/server/node_modules/effect/dist/${module}.js`);

const DateTime = await effect("DateTime");
const Effect = await effect("Effect");
const Layer = await effect("Layer");
const References = await effect("References");
const SqlClient = await effect("sql/SqlClient");
const Sqlite = await fromRoot("apps/server/src/persistence/Sqlite.ts");
const ProjectionStore = await fromRoot("apps/server/src/orchestration-v2/ProjectionStore.ts");

const START = Date.parse("2026-05-01T00:00:00.000Z");
const HOUR = 3600;
const at = (seconds: number) => new Date(START + seconds * 1000).toISOString();
const RESET = at(HOUR);

const literal = (value: Any) =>
  value === null || value === undefined
    ? "NULL"
    : typeof value === "number"
      ? `${value}`
      : `'${(typeof value === "string" ? value : JSON.stringify(value)).replaceAll("'", "''")}'`;
const put = (table: string, row: Any) =>
  `INSERT OR REPLACE INTO orchestration_v2_projection_${table} (${Object.keys(row).join(", ")}) VALUES (${Object.values(row).map(literal).join(", ")})`;

const thread = (id: string, changes: Any = {}) => {
  const payload = {
    createdBy: "user",
    creationSource: "web",
    id,
    projectId: "project-1",
    title: id,
    providerInstanceId: "codex",
    modelSelection: { instanceId: "codex", model: "gpt-5.4" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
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
    ...changes,
  };
  return put("threads", {
    thread_id: id,
    project_id: payload.projectId,
    title: id,
    default_provider: "codex",
    runtime_mode: payload.runtimeMode,
    interaction_mode: payload.interactionMode,
    created_at: payload.createdAt,
    updated_at: payload.updatedAt,
    archived_at: payload.archivedAt,
    deleted_at: payload.deletedAt,
    payload_json: payload,
    provider_instance_id: "codex",
  });
};
const run = (threadId: string, ordinal: number, status: string, changes: Any = {}) => {
  const payload = {
    id: `${threadId}:run-${ordinal}`,
    threadId,
    ordinal,
    providerInstanceId: "codex",
    modelSelection: { instanceId: "codex", model: "gpt-5.4" },
    providerThreadId: null,
    userMessageId: `${threadId}:message-${ordinal}`,
    rootNodeId: `${threadId}:node-${ordinal}`,
    activeAttemptId: null,
    status,
    requestedAt: at(0),
    startedAt: at(0),
    completedAt: at(ordinal),
    checkpointId: null,
    contextHandoffId: null,
    ...changes,
  };
  return put("runs", {
    run_id: payload.id,
    thread_id: threadId,
    ordinal,
    provider: "codex",
    status,
    requested_at: payload.requestedAt,
    completed_at: payload.completedAt,
    payload_json: payload,
    provider_instance_id: "codex",
  });
};
const LIMIT = {
  class: "usage_limit",
  message: "Plan limit reached.",
  resetAt: RESET,
  code: "usageLimitExceeded",
  retryable: null,
};
const error = (threadId: string, ordinal: number, failure: Any = {}, changes: Any = {}) => {
  const payload = {
    id: `${threadId}:error-${ordinal}`,
    threadId,
    runId: `${threadId}:run-1`,
    nodeId: `${threadId}:node-1`,
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal,
    status: "failed",
    title: "Usage limit reached",
    startedAt: at(0),
    completedAt: at(1),
    updatedAt: at(1),
    type: "error",
    failure: { ...LIMIT, ...failure },
    ...changes,
  };
  return put("turn_items", {
    turn_item_id: payload.id,
    thread_id: threadId,
    run_id: payload.runId,
    node_id: payload.nodeId,
    ordinal,
    type: payload.type,
    status: payload.status,
    updated_at: payload.updatedAt,
    payload_json: payload,
  });
};
const session = (threadId: string, id: string, lastError: string | null, seconds = 0) => [
  put("provider_sessions", {
    provider_session_id: id,
    provider: "codex",
    status: lastError === null ? "ready" : "error",
    updated_at: at(seconds),
    payload_json: { id, lastError },
    driver: "codex",
    provider_instance_id: "codex",
  }),
  put("provider_session_bindings", { provider_session_id: id, thread_id: threadId }),
];
const limited = (threadId: string, changes: Any = {}) => [
  thread(threadId, changes),
  run(threadId, 1, "failed"),
  error(threadId, 1),
];
const armed = (changes: Any = {}, runId = "a:run-1") => ({
  runId,
  resetAt: RESET,
  autoResume: true,
  ...changes,
});
const child = (parent: string) => ({
  lineage: { parentThreadId: parent, relationshipToParent: "subagent", rootThreadId: parent },
});
const forget = (table: string, column: string, id: string) =>
  `DELETE FROM orchestration_v2_projection_${table} WHERE ${column} = ${literal(id)}`;
const request = put("runtime_requests", {
  runtime_request_id: "request-1",
  thread_id: "a",
  node_id: "a:node-1",
  kind: "approval",
  status: "pending",
  created_at: at(1),
  payload_json: {},
});

// Each step changes rows; then every reading below is taken.
const scenarios: Record<string, string[][]> = {
  "the latest failed root turn": [
    [...limited("a"), thread("b"), run("b", 1, "failed")],
    [run("a", 2, "queued", { startedAt: null, completedAt: null })],
    [run("a", 3, "cancelled", { startedAt: null, completedAt: at(9) })],
    [run("a", 4, "completed", { completedAt: at(0) })],
    [run("a", 5, "completed", { completedAt: at(20) })],
    [forget("runs", "run_id", "a:run-5"), run("a", 6, "running", { completedAt: null })],
    [forget("runs", "run_id", "a:run-6")],
    [error("a", 3, { class: "provider_error", message: "Child failed." }, { nodeId: "other" })],
    [error("a", 4, { class: "provider_error", message: "Provider failed." })],
    [forget("turn_items", "turn_item_id", "a:error-4")],
    ...["running", "completed", "interrupted", "cancelled", "rolled_back"].map((status) => [
      run("a", 1, status),
    ]),
    [run("a", 1, "failed", { rootNodeId: "a:node-new" })],
  ],
  "a thread that is put away": [
    limited("a", { archivedAt: at(2) }),
    [thread("a", { settledOverride: "settled", settledAt: at(2) })],
    [thread("a", { deletedAt: at(2) })],
    [thread("a", { settledOverride: "active" })],
    [request],
  ],
  "a failure that names no usable reset": [
    [...limited("a"), error("a", 1, { resetAt: null })],
    [error("a", 1, { resetAt: at(0) })],
    [error("a", 1, { resetAt: "2026-05-01T03:00:00+02:00" })],
    [error("a", 1, { resetAt: "soon" })],
    [run("a", 1, "failed", { completedAt: null }), error("a", 1)],
    [
      put("turn_items", {
        turn_item_id: "broken",
        thread_id: "a",
        run_id: "a:run-1",
        node_id: "a:node-1",
        ordinal: 99,
        type: "error",
        status: "failed",
        updated_at: at(99),
        payload_json: "{broken",
      }),
    ],
  ],
  "a recovery that was chosen": [
    limited("a", { limitRecovery: armed({ requestId: "choice-1" }) }),
    [thread("a", { limitRecovery: armed({ autoResume: false }) })],
    [thread("a", { limitRecovery: armed({}, "a:run-0") })],
    [thread("a", { limitRecovery: armed({ resetAt: at(60) }) })],
    [thread("a", { limitRecovery: armed(), snoozedUntil: at(HOUR + 60), snoozedAt: at(1) })],
    [thread("a", { limitRecovery: armed(), snoozedUntil: at(HOUR - 60), snoozedAt: at(1) })],
    [thread("a", { limitRecovery: armed({ resetAt: "2026-05-01T01:00:00.4567Z" }) })],
    [
      thread("a", { limitRecovery: armed() }),
      thread("b", { limitRecovery: armed({ resetAt: at(120) }, "b:run-1") }),
      thread("c", { limitRecovery: armed({ resetAt: at(30) }), deletedAt: at(1) }),
      thread("d", { snoozedUntil: at(40), snoozedAt: at(1) }),
    ],
  ],
  "a subagent of a parent that is put away": [
    [
      thread("p-settled", { settledOverride: "settled", settledAt: at(0) }),
      thread("p-archived", { archivedAt: at(0) }),
      thread("p-deleted", { deletedAt: at(0) }),
      thread("p-open"),
      ...["settled", "archived", "deleted", "open", "gone"].flatMap((state) =>
        limited(`child-${state}`, child(`p-${state}`)),
      ),
    ],
    [
      thread("child-settled", {
        ...child("p-settled"),
        limitRecovery: armed({}, "child-settled:run-1"),
      }),
    ],
  ],
  "the last error of the session": [
    [...limited("a"), ...session("a", "session-1", null)],
    session("a", "session-1", "Provider process exited."),
    session("a", "session-1", "Plan limit reached."),
    session("a", "session-2", "Newer.", 5),
    [...session("a", "session-2", null, 5), ...session("b", "session-3", "Of another.", 9)],
  ],
  "rows that do not decode": [
    [...limited("a"), thread("a", { projectId: 4 })],
    [thread("a"), error("a", 1, { message: "" })],
    [thread("a", { title: "Half \ud83d" }), error("a", 1, { message: "Half \ud83d" })],
  ],
};

const readings = [
  { now: at(2), autoResume: true, snooze: false },
  { now: at(2), autoResume: false, snooze: true },
  { now: at(2), autoResume: false, snooze: false },
  { now: RESET, autoResume: true, snooze: false },
  { now: RESET, autoResume: false, snooze: true },
  { now: at(2 * HOUR), autoResume: false, snooze: false },
];

const encoded = (value: Any): Any =>
  DateTime.isDateTime(value)
    ? DateTime.formatIso(value)
    : Array.isArray(value)
      ? value.map(encoded)
      : value !== null && typeof value === "object"
        ? Object.fromEntries(Object.entries(value).map(([key, field]) => [key, encoded(field)]))
        : value;

const play = (steps: string[][]) =>
  Effect.runPromise(
    Effect.gen(function* () {
      const store = yield* ProjectionStore.ProjectionStoreV2;
      const sql = yield* SqlClient.SqlClient;
      const recorded: Any[] = [];
      for (const statements of steps) {
        for (const statement of statements) yield* sql.unsafe(statement);
        const answers: Any[] = [];
        for (const { now, autoResume, snooze } of readings) {
          const input = { now: DateTime.makeUnsafe(now), autoResume, snooze };
          const candidates = yield* store
            .getLimitRecoveryCandidates(input)
            .pipe(Effect.catch(() => Effect.succeed("error")));
          answers.push({
            candidates: encoded(candidates),
            wakeAt: yield* store.getLimitRecoveryWakeAt(input.now),
          });
        }
        recorded.push({ statements, answers });
      }
      return recorded;
    }).pipe(
      Effect.provide(ProjectionStore.layer.pipe(Layer.provideMerge(Sqlite.layerMemory))),
      Effect.provideService(References.MinimumLogLevel, "None"),
    ),
  );

const lines = [JSON.stringify({ readings })];
for (const [name, steps] of Object.entries(scenarios)) {
  lines.push(JSON.stringify({ name, steps: await play(steps) }));
}
fs.writeFileSync(path.join(here, "node.jsonl"), `${lines.join("\n")}\n`);
console.log(`${lines.length - 1} scenarios`);
