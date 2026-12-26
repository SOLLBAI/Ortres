// Run `node rust/fixtures/golden/thread_projection/generate.mts [outDir]` with dependencies
// installed, then `vp fmt rust/fixtures/golden/thread_projection`. ORTRES_ROOT reads the sources of
// another checkout. README.md lists what each file records.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

const FIXED_NOW = Date.parse("2026-02-01T00:00:00.000Z");
Date.now = () => FIXED_NOW;

const here = NodePath.dirname(NodeURL.fileURLToPath(import.meta.url));
const root = process.env.ORTRES_ROOT ?? NodePath.resolve(here, "../../../..");
const fromRoot = (p: string) => NodeURL.pathToFileURL(NodePath.join(root, p)).href;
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
const Paging = await import(fromRoot("apps/server/src/orchestration-v2/threadHistoryPaging.ts"));
const Wire = await import(fromRoot("apps/server/src/orchestration-v2/WireProjection.ts"));
const Orchestrator = await import(fromRoot("apps/server/src/orchestration-v2/Orchestrator.ts"));

const outDir = process.argv[2] ?? here;
NodeFS.mkdirSync(outDir, { recursive: true });

const decodeEvent = Schema.decodeUnknownSync(
  Schema.toCodecJson(contracts.OrchestrationV2DomainEvent),
);
const encodeProjection = Schema.encodeSync(
  Schema.toCodecJson(contracts.OrchestrationV2ThreadProjection),
);
const encodeRpcError = Schema.encodeSync(
  Schema.toCodecJson(contracts.OrchestrationV2GetThreadProjectionError),
);

// The `<kind>_min` payloads of the O49a-c goldens, so every record here is one those codecs cover.
const goldenCases = (dir: string): Record<string, any> =>
  Object.fromEntries(
    JSON.parse(NodeFS.readFileSync(NodePath.join(here, "..", dir, "cases.json"), "utf8")).map(
      (entry: { name: string; payload: string }) => [entry.name, entry.payload],
    ),
  );
const minimalItems = goldenCases("turn_item_payload");
const minimalRecords = {
  ...goldenCases("projection_run_payloads"),
  ...goldenCases("projection_provider_payloads"),
};
const minItem = (kind: string): Any => JSON.parse(minimalItems[`${kind}_min`]);
const min = (name: string): Any => JSON.parse(minimalRecords[`${name}_min`]);

type Any = Record<string, any>;

const T0 = Date.parse("2026-01-01T00:00:00.000Z");
const iso = (minutes: number) => new Date(T0 + minutes * 60_000).toISOString();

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
    return store
      .apply(decoded)
      .pipe(
        Effect.tapError((error: any) =>
          Effect.sync(() => console.error(event.type, event.payload?.id, error?.cause?.reason)),
        ),
      );
  };

  const threadPayload = (id: string, overrides: Any = {}): Any => ({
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
  });
  const thread = (id: string, overrides: Any = {}) =>
    apply({ type: "thread.created", threadId: id, payload: threadPayload(id, overrides) });
  const threadEvent = (id: string, type: string, overrides: Any) =>
    apply({ type, threadId: id, payload: threadPayload(id, overrides) });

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

  const record = (type: string, kind: string, threadId: string, payload: Any, runId?: string) =>
    apply({
      type,
      threadId,
      ...(runId === undefined ? {} : { runId }),
      payload: { ...min(kind), ...payload },
    });

  // Rows of the event log, which `apply` does not write: `getThreadSnapshotWindow` reads the
  // thread's latest v2 sequence from it.
  let sequence = 0;
  const events = (
    streamId: string,
    count: number,
    { aggregateKind = "thread", version = 2 }: { aggregateKind?: string; version?: number } = {},
  ) =>
    Effect.gen(function* () {
      const sql = yield* SqlClient.SqlClient;
      for (let index = 0; index < count; index++) {
        sequence += 1;
        yield* sql`INSERT INTO orchestration_events (
          sequence, event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
          actor_kind, payload_json, metadata_json, application_event_version
        ) VALUES (
          ${sequence}, ${`log:${sequence}`}, ${aggregateKind}, ${streamId}, ${sequence},
          'thread.meta-updated', ${iso(sequence)}, 'client', '{}', '{}', ${version}
        )`;
      }
    });

  return { apply, thread, threadEvent, run, attempt, item, record, events };
};

type World = ReturnType<typeof world>;

const TURN_ITEM_KINDS = [
  "notification",
  "user_message",
  "assistant_message",
  "reasoning",
  "proposed_plan",
  "todo_list",
  "user_input_request",
  "file_change",
  "command_execution",
  "file_search",
  "web_search",
  "approval_request",
  "checkpoint",
  "run_interrupt_request",
  "run_interrupt_result",
  "system_notice",
  "error",
  "compaction",
  "handoff",
  "fork",
  "thread_created",
  "secret_request",
  "link_request",
  "subagent",
  "dynamic_tool",
];

// Threads that are not run forks: their projection is their own rows.
const buildLocalWorld = (w: World) =>
  Effect.gen(function* () {
    // plain: three runs, every turn item kind, and one row of every other record.
    yield* w.thread("plain", { worktreePath: "/repo/plain", branch: "main" });
    yield* w.run("plain", "run-p1", 1, "completed", { rootNodeId: "node:attempt-p1a" });
    yield* w.run("plain", "run-p2", 2, "completed");
    yield* w.run("plain", "run-p3", 3, "running");
    yield* w.attempt("plain", "run-p1", "attempt-p1a", 1, { status: "superseded" });
    yield* w.attempt("plain", "run-p1", "attempt-p1b", 2, { status: "completed" });
    yield* w.attempt("plain", "run-p3", "attempt-p3a", 1, { status: "running" });
    yield* w.attempt("plain", "run-p2", "attempt-p2a", 1, { status: "completed" });
    // Kinds go round the three runs; ordinals are written out of order and two tie.
    for (const [index, kind] of TURN_ITEM_KINDS.entries()) {
      const runId = ["run-p1", "run-p2", "run-p3"][index % 3]!;
      const ordinal = kind === "assistant_message" ? 1 : 30 - index;
      const extra: Any =
        kind === "user_message"
          ? { messageId: "message:plain-user" }
          : kind === "assistant_message"
            ? { messageId: "message:plain-assistant" }
            : kind === "fork"
              ? // A fork's providerThreadId is optional rather than nullable; apply cannot bind
                // a missing one.
                {
                  providerThreadId: "pt-plain",
                  source: { type: "run", threadId: "plain", runId: "run-p1" },
                  targetThreadId: "side",
                }
              : kind === "run_interrupt_result"
                ? // Superseded attempt root, and run-p1 has no interrupt request: hidden.
                  { runId: "run-p1", nodeId: "node:attempt-p1a" }
                : {};
      yield* w.item("plain", extra.runId ?? runId, kind, `item-plain-${kind}`, ordinal, extra);
    }
    yield* w.item("plain", null, "system_notice", "item-plain-runless", 31);
    // Same ordinal, written later, sorts first by id.
    yield* w.item("plain", "run-p3", "reasoning", "item-plain-a-tie", 31);
    // A second interrupt result on the superseded root of a run that has a request: shown.
    yield* w.attempt("plain", "run-p2", "attempt-p2b", 2, { status: "superseded" });
    yield* w.item("plain", "run-p2", "run_interrupt_request", "item-plain-stop-p2", 32);
    yield* w.item("plain", "run-p2", "run_interrupt_result", "item-plain-steer-p2", 33, {
      nodeId: "node:attempt-p2b",
    });
    yield* w.record("node.updated", "node", "plain", {
      id: "node:plain-a",
      threadId: "plain",
      runId: "run-p1",
      rootNodeId: "node:plain-a",
      startedAt: iso(3),
    });
    yield* w.record("node.updated", "node", "plain", {
      id: "node:plain-b",
      threadId: "plain",
      runId: "run-p1",
      rootNodeId: "node:plain-a",
      parentNodeId: "node:plain-a",
      kind: "tool_call",
      status: "completed",
      startedAt: null,
    });
    yield* w.record("subagent.updated", "subagent", "plain", {
      id: "node:plain-b",
      threadId: "plain",
      runId: "run-p1",
      parentNodeId: "node:plain-a",
      providerThreadId: "pt-plain-sub",
      startedAt: iso(4),
    });
    yield* w.record("provider-session.attached", "provider_session", "plain", {
      id: "ps-plain",
      updatedAt: iso(2),
    });
    yield* w.record("provider-session.attached", "provider_session", "plain", {
      id: "ps-plain-b",
      updatedAt: iso(1),
    });
    yield* w.record("provider-thread.updated", "provider_thread", "plain", {
      id: "pt-plain",
      appThreadId: "plain",
      providerSessionId: "ps-plain",
      status: "idle",
      firstRunOrdinal: 2,
      lastRunOrdinal: 3,
    });
    yield* w.record("provider-thread.updated", "provider_thread", "plain", {
      id: "pt-plain-owned",
      ownerNodeId: "node:plain-a",
      firstRunOrdinal: 1,
    });
    yield* w.record("provider-thread.updated", "provider_thread", "plain", {
      id: "pt-plain-sub",
    });
    yield* w.record("provider-turn.updated", "provider_turn", "plain", {
      id: "pturn-plain-2",
      providerThreadId: "pt-plain",
      nodeId: "node:plain-a",
      ordinal: 2,
    });
    yield* w.record("provider-turn.updated", "provider_turn", "plain", {
      id: "pturn-plain-1",
      providerThreadId: "pt-plain",
      nodeId: "node:plain-a",
      ordinal: 1,
    });
    yield* w.record("runtime-request.updated", "runtime_request", "plain", {
      id: "req-plain-b",
      nodeId: "node:plain-a",
      status: "resolved",
      createdAt: iso(5),
      resolvedAt: iso(6),
    });
    yield* w.record("runtime-request.updated", "runtime_request", "plain", {
      id: "req-plain-a",
      nodeId: "node:plain-a",
      status: "resolved",
      createdAt: iso(5),
      resolvedAt: iso(6),
    });
    // Messages: two with turn items (the assistant one sorts first by ordinal), one without.
    yield* w.record("message.updated", "message", "plain", {
      id: "message:plain-user",
      threadId: "plain",
      runId: "run-p1",
      createdAt: iso(1),
      updatedAt: iso(1),
    });
    yield* w.record("message.updated", "message", "plain", {
      id: "message:plain-assistant",
      threadId: "plain",
      runId: "run-p2",
      role: "assistant",
      createdBy: "agent",
      creationSource: "provider",
      createdAt: iso(2),
      updatedAt: iso(2),
    });
    yield* w.record("message.updated", "message", "plain", {
      id: "message:plain-loose",
      threadId: "plain",
      runId: null,
      createdAt: iso(0),
      updatedAt: iso(0),
    });
    yield* w.record("plan.updated", "plan", "plain", {
      id: "plan:plain-b",
      threadId: "plain",
      runId: "run-p2",
      nodeId: "node:plain-a",
    });
    yield* w.record("plan.updated", "plan_todo", "plain", {
      id: "plan:plain-a",
      threadId: "plain",
      runId: "run-p3",
      nodeId: "node:plain-a",
      status: "active",
    });
    yield* w.record("checkpoint-scope.created", "checkpoint_scope", "plain", {
      id: "scope-plain",
      threadId: "plain",
      nodeId: "node:plain-a",
    });
    yield* w.record("checkpoint.captured", "checkpoint", "plain", {
      id: "cp-plain-1",
      threadId: "plain",
      scopeId: "scope-plain",
      nodeId: "node:plain-a",
      ordinalWithinScope: 1,
    });
    yield* w.record("checkpoint.captured", "checkpoint", "plain", {
      id: "cp-plain-0",
      threadId: "plain",
      scopeId: "scope-plain",
      nodeId: "node:plain-a",
    });
    yield* w.record("context-handoff.updated", "context_handoff", "plain", {
      id: "handoff-plain",
      threadId: "plain",
      targetRunId: "run-p2",
    });
    yield* w.record("context-transfer.created", "context_transfer", "plain", {
      id: "ct-plain-out",
      sourceThreadId: "plain",
      targetThreadId: "nodefork",
      sourcePoint: { threadId: "plain" },
    });
    yield* w.threadEvent("plain", "thread.metadata-updated", {
      worktreePath: "/repo/plain",
      branch: "main",
      activeProviderThreadId: "pt-plain",
      updatedAt: iso(40),
    });

    // side: a side chat forked from a run, which shows only its own rows.
    yield* w.thread("side", {
      forkedFrom: { type: "run", threadId: "plain", runId: "run-p1" },
      lineage: {
        parentThreadId: "plain",
        relationshipToParent: null,
        rootThreadId: "plain",
        sideChat: true,
      },
    });
    yield* w.run("side", "run-s1", 1, "completed");
    yield* w.item("side", "run-s1", "user_message", "item-side-1", 1);
    yield* w.item("side", "run-s1", "assistant_message", "item-side-2", 2);

    // rolled: a rolled-back run whose rows stay stored, a held queued turn and a cancelled one.
    yield* w.thread("rolled", {});
    yield* w.run("rolled", "run-r1", 1, "completed");
    yield* w.item("rolled", "run-r1", "user_message", "item-rolled-1", 1);
    yield* w.item("rolled", "run-r1", "assistant_message", "item-rolled-2", 2);
    yield* w.run("rolled", "run-r2", 2, "rolled_back");
    yield* w.item("rolled", "run-r2", "user_message", "item-rolled-3", 3);
    yield* w.item("rolled", "run-r2", "command_execution", "item-rolled-4", 4);
    yield* w.run("rolled", "run-r3", 3, "queued");
    yield* w.item("rolled", "run-r3", "user_message", "item-rolled-5", 5, {
      inputIntent: "queued_turn",
    });
    yield* w.run("rolled", "run-r4", 4, "cancelled", { startedAt: null });
    yield* w.item("rolled", "run-r4", "user_message", "item-rolled-6", 6, {
      inputIntent: "queued_turn",
    });
    yield* w.item("rolled", "run-r4", "system_notice", "item-rolled-7", 7);
    yield* w.run("rolled", "run-r5", 5, "cancelled");
    yield* w.item("rolled", "run-r5", "user_message", "item-rolled-8", 8, {
      inputIntent: "queued_turn",
    });

    // pending: a pending approval and a secret request in a waiting run.
    yield* w.thread("pending", {});
    yield* w.run("pending", "run-w1", 1, "waiting", { rootNodeId: "node:pending" });
    yield* w.record("node.updated", "node", "pending", {
      id: "node:pending",
      threadId: "pending",
      runId: "run-w1",
      rootNodeId: "node:pending",
      status: "waiting",
      startedAt: iso(1),
    });
    yield* w.item("pending", "run-w1", "user_message", "item-pending-1", 1);
    yield* w.item("pending", "run-w1", "approval_request", "item-pending-2", 2, {
      nodeId: "node:pending",
      status: "waiting",
      completedAt: null,
      requestId: "req-pending",
    });
    yield* w.item("pending", "run-w1", "secret_request", "item-pending-3", 3, {
      nodeId: "node:pending",
      status: "waiting",
      completedAt: null,
      label: "API key",
      reason: "Needed for deploy",
    });
    yield* w.record("runtime-request.updated", "runtime_request", "pending", {
      id: "req-pending",
      nodeId: "node:pending",
      kind: "command",
      responseCapability: { type: "live", providerSessionId: "ps-plain" },
      createdAt: iso(2),
    });

    // nodefork and ptfork: forks that are not run forks keep only their own rows.
    yield* w.thread("nodefork", { forkedFrom: { type: "node", nodeId: "node:plain-a" } });
    yield* w.run("nodefork", "run-n1", 1, "completed");
    yield* w.item("nodefork", "run-n1", "user_message", "item-nodefork-1", 1);
    yield* w.thread("ptfork", {
      forkedFrom: {
        type: "provider_thread",
        providerThreadId: "pt-plain",
        providerTurnId: "pturn-plain-1",
      },
    });
    yield* w.item("ptfork", null, "assistant_message", "item-ptfork-1", 1);

    // The event log: the latest v2 thread event of a stream is its snapshot sequence.
    yield* w.events("plain", 3);
    yield* w.events("pending", 2);
    yield* w.events("plain", 1, { version: 1 });
    yield* w.events("plain", 1, { aggregateKind: "project" });

    // broken: a stored item Node's decode rejects fails the whole read.
    yield* w.thread("broken", {});
    yield* w.run("broken", "run-b1", 1, "completed");
    yield* w.item("broken", "run-b1", "user_message", "item-broken-1", 1);
    const sql = yield* SqlClient.SqlClient;
    yield* sql`UPDATE orchestration_v2_projection_turn_items
      SET payload_json = json_set(payload_json, '$.status', 'no_such_status')
      WHERE turn_item_id = 'item-broken-1'`;
  });

const runFork = (threadId: string, runId: string) => ({ type: "run", threadId, runId });

// Run forks: their projection inherits the source thread's rows through the fork run.
const buildForkWorld = (w: World) =>
  Effect.gen(function* () {
    // src: a v1 import with runless items and runs rolled back before and after the forks.
    yield* w.thread("src", { historyOrigin: "v1_import" });
    yield* w.item("src", null, "user_message", "item-src-0a", 1);
    yield* w.item("src", null, "assistant_message", "item-src-0b", 2);
    yield* w.run("src", "run-s1", 1, "completed");
    yield* w.item("src", "run-s1", "user_message", "item-src-1", 3);
    // A fork item of the source's own is inherited twice: as a visible row and as a local one.
    yield* w.item("src", "run-s1", "fork", "item-src-fork", 4, {
      providerThreadId: "pt-src",
      source: { type: "run", threadId: "elsewhere", runId: "run-x" },
      targetThreadId: "src",
    });
    yield* w.run("src", "run-s2", 2, "rolled_back", { completedAt: iso(5) });
    yield* w.item("src", "run-s2", "user_message", "item-src-2", 5);
    yield* w.run("src", "run-s3", 3, "rolled_back", { completedAt: iso(20) });
    yield* w.item("src", "run-s3", "user_message", "item-src-3", 6);
    yield* w.item("src", "run-s3", "assistant_message", "item-src-3b", 7);
    yield* w.run("src", "run-s4", 4, "completed");
    yield* w.item("src", "run-s4", "user_message", "item-src-4", 8);
    // Rolled back after the forks but before it started, with a cancelled attempt: held, so
    // its queued input hides and its other rows show.
    yield* w.run("src", "run-s5", 5, "rolled_back", { startedAt: null, completedAt: iso(25) });
    yield* w.attempt("src", "run-s5", "attempt-s5", 1, { status: "cancelled" });
    yield* w.item("src", "run-s5", "user_message", "item-src-5", 9, {
      inputIntent: "queued_turn",
    });
    yield* w.item("src", "run-s5", "system_notice", "item-src-5b", 10);
    // Rolled back after it started, with a cancelled attempt: its queued input shows.
    yield* w.run("src", "run-s6", 6, "rolled_back", { completedAt: iso(30) });
    yield* w.attempt("src", "run-s6", "attempt-s6", 1, { status: "cancelled" });
    yield* w.item("src", "run-s6", "user_message", "item-src-6", 11, {
      inputIntent: "queued_turn",
    });
    yield* w.run("src", "run-s7", 7, "completed");
    yield* w.item("src", "run-s7", "user_message", "item-src-7", 12);

    // f1: a run fork of src through run-s6, with rows of its own.
    yield* w.thread("f1", {
      createdAt: iso(10),
      forkedFrom: runFork("src", "run-s6"),
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "src" },
    });
    yield* w.run("f1", "run-f1a", 1, "completed");
    yield* w.item("f1", "run-f1a", "user_message", "item-f1-1", 1);
    yield* w.item("f1", "run-f1a", "assistant_message", "item-f1-2", 2);
    yield* w.run("f1", "run-f1b", 2, "rolled_back");
    yield* w.item("f1", "run-f1b", "user_message", "item-f1-3", 3);

    // f2: a fork of the fork, two levels deep.
    yield* w.thread("f2", {
      createdAt: iso(12),
      forkedFrom: runFork("f1", "run-f1a"),
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "src" },
    });
    yield* w.run("f2", "run-f2a", 1, "running");
    yield* w.item("f2", "run-f2a", "user_message", "item-f2-1", 1);

    // fbefore: forked from run-s2, which was rolled back before the fork.
    yield* w.thread("fbefore", { createdAt: iso(10), forkedFrom: runFork("src", "run-s2") });
    // fafter: forked from run-s3, which was rolled back after the fork.
    yield* w.thread("fafter", { createdAt: iso(10), forkedFrom: runFork("src", "run-s3") });
    yield* w.item("fafter", null, "assistant_message", "item-fafter-1", 1);

    // fdeleted: the source thread was deleted; its rows stay.
    yield* w.thread("gone", {});
    yield* w.run("gone", "run-g1", 1, "completed");
    yield* w.item("gone", "run-g1", "user_message", "item-gone-1", 1);
    yield* w.threadEvent("gone", "thread.deleted", { updatedAt: iso(3), deletedAt: iso(3) });
    yield* w.thread("fdeleted", { createdAt: iso(10), forkedFrom: runFork("gone", "run-g1") });
    // fnorun: the source has no such run; only the marker and the fork's own rows show.
    yield* w.thread("fnorun", { createdAt: iso(10), forkedFrom: runFork("src", "run-missing") });
    yield* w.run("fnorun", "run-fn1", 1, "completed");
    yield* w.item("fnorun", "run-fn1", "user_message", "item-fnorun-1", 1);
    // fmissing: the source thread is not stored.
    yield* w.thread("fmissing", { forkedFrom: runFork("nosuch", "run-n") });
    // fbadsrc: the source has a row Node's decode rejects.
    yield* w.thread("badsrc", {});
    yield* w.run("badsrc", "run-bs1", 1, "completed");
    yield* w.item("badsrc", "run-bs1", "user_message", "item-badsrc-1", 1);
    yield* w.thread("fbadsrc", { forkedFrom: runFork("badsrc", "run-bs1") });
    const sql = yield* SqlClient.SqlClient;
    yield* sql`UPDATE orchestration_v2_projection_runs
      SET payload_json = json_set(payload_json, '$.status', 'no_such_status')
      WHERE run_id = 'run-bs1'`;

    // c1 and c2 fork from each other; self forks from itself.
    yield* w.thread("c1", { createdAt: iso(10), forkedFrom: runFork("c2", "run-c2") });
    yield* w.run("c1", "run-c1", 1, "completed");
    yield* w.item("c1", "run-c1", "user_message", "item-c1-1", 1);
    yield* w.thread("c2", { createdAt: iso(10), forkedFrom: runFork("c1", "run-c1") });
    yield* w.run("c2", "run-c2", 1, "completed");
    yield* w.item("c2", "run-c2", "user_message", "item-c2-1", 1);
    yield* w.thread("self", { createdAt: iso(10), forkedFrom: runFork("self", "run-self") });
    yield* w.run("self", "run-self", 1, "completed");
    yield* w.item("self", "run-self", "user_message", "item-self-1", 1);

    // fturns: a fork whose own rows fill a page of user turns; a window only counts the
    // inherited rows.
    yield* w.thread("fturns", { createdAt: iso(10), forkedFrom: runFork("src", "run-s4") });
    for (let turn = 1; turn <= 11; turn++) {
      yield* w.run("fturns", `run-ft${turn}`, turn, "completed");
      yield* w.item("fturns", `run-ft${turn}`, "user_message", `item-ft-${turn}a`, turn * 2 - 1, {
        messageId: `message:ft-${turn}a`,
      });
      yield* w.item("fturns", `run-ft${turn}`, "assistant_message", `item-ft-${turn}b`, turn * 2, {
        messageId: `message:ft-${turn}b`,
      });
    }
    // fquiet: a fork with a page of its own rows and no user turn keeps only its rows.
    yield* w.thread("fquiet", { createdAt: iso(10), forkedFrom: runFork("src", "run-s4") });
    yield* w.run("fquiet", "run-fq1", 1, "completed");
    for (let index = 1; index <= 6; index++) {
      yield* w.item("fquiet", "run-fq1", "assistant_message", `item-fq-${index}`, index);
    }
    yield* w.events("f2", 2);
    yield* w.events("f1", 1);
  });

// Long runs whose completed work folds into deferred groups, and dynamic tools whose output stays
// inline.
const buildWorkWorld = (w: World) =>
  Effect.gen(function* () {
    let ordinal = 0;
    const user = (threadId: string, runId: string, id: string, extra: Any = {}) =>
      w.item(threadId, runId, "user_message", id, ++ordinal, {
        messageId: `message:${id}`,
        ...extra,
      });
    const assistant = (threadId: string, runId: string, id: string) =>
      w.item(threadId, runId, "assistant_message", id, ++ordinal, { messageId: `message:${id}` });
    const work = (threadId: string, runId: string, kind: string, prefix: string, count: number) =>
      Effect.gen(function* () {
        for (let index = 1; index <= count; index++) {
          yield* w.item(threadId, runId, kind, `${prefix}-${index}`, ++ordinal);
        }
      });

    // work: four runs. run-w1 folds one group; run-w2 folds two (a steer starts a segment);
    // run-w3 has a failed error, which blocks folding; run-w4 is still running.
    yield* w.thread("work", {});
    yield* w.run("work", "run-w1", 1, "completed");
    yield* user("work", "run-w1", "item-w1-user");
    yield* work("work", "run-w1", "command_execution", "item-w1-cmd", 160);
    yield* assistant("work", "run-w1", "item-w1-answer");
    yield* w.run("work", "run-w2", 2, "completed");
    yield* user("work", "run-w2", "item-w2-user");
    yield* work("work", "run-w2", "reasoning", "item-w2-think", 152);
    yield* user("work", "run-w2", "item-w2-steer", { inputIntent: "steer" });
    yield* work("work", "run-w2", "file_change", "item-w2-edit", 151);
    yield* assistant("work", "run-w2", "item-w2-answer");
    yield* w.run("work", "run-w3", 3, "completed");
    yield* user("work", "run-w3", "item-w3-user");
    yield* work("work", "run-w3", "command_execution", "item-w3-cmd", 151);
    yield* w.item("work", "run-w3", "error", "item-w3-error", ++ordinal, { status: "failed" });
    yield* w.run("work", "run-w4", 4, "running");
    yield* w.attempt("work", "run-w4", "attempt-w4", 1, { status: "running" });
    yield* user("work", "run-w4", "item-w4-user");
    yield* work("work", "run-w4", "command_execution", "item-w4-cmd", 3);
    yield* w.events("work", 4);

    // inline: a folded group of dynamic tools, except the ones whose output stays inline.
    ordinal = 0;
    yield* w.thread("inline", {});
    yield* w.run("inline", "run-i1", 1, "completed");
    yield* user("inline", "run-i1", "item-i1-user");
    for (let index = 1; index <= 153; index++) {
      const extra: Any =
        index === 50
          ? { toolName: "render", output: { htmlRender: { html: "<p>hi</p>" } } }
          : index === 100
            ? { toolName: "delegate_task", input: { prompt: "go" } }
            : { toolName: "read_file", input: { path: `/repo/${index}.ts` }, output: "ok" };
      yield* w.item("inline", "run-i1", "dynamic_tool", `item-i1-tool-${index}`, ++ordinal, extra);
    }
    yield* assistant("inline", "run-i1", "item-i1-answer");
    yield* w.run("inline", "run-i2", 2, "completed");
    yield* user("inline", "run-i2", "item-i2-user");
    yield* w.item("inline", "run-i2", "dynamic_tool", "item-i2-image", ++ordinal, {
      toolName: "view_image",
      viewedImagePath: "/repo/shot.png",
      input: { path: "/repo/shot.png" },
    });
    yield* w.item("inline", "run-i2", "dynamic_tool", "item-i2-send", ++ordinal, {
      toolName: "Send_To_User",
      input: { text: "done" },
    });
    yield* assistant("inline", "run-i2", "item-i2-answer");

    // turns: more user turns than a window keeps.
    ordinal = 0;
    yield* w.thread("turns", {});
    for (let turn = 1; turn <= 14; turn++) {
      yield* w.run("turns", `run-t${turn}`, turn, "completed");
      yield* user("turns", `run-t${turn}`, `item-t${turn}-user`);
      yield* work("turns", `run-t${turn}`, "command_execution", `item-t${turn}-cmd`, 2);
      yield* assistant("turns", `run-t${turn}`, `item-t${turn}-answer`);
    }
  });

// Rows the wire projection trims: long command output, large dynamic tool values, failed diffs,
// long subagent bodies, handoff summaries, checkpoints over 200 files, plans and handoffs the
// bounded snapshot keeps only a stub of.
const buildWireWorld = (w: World) =>
  Effect.gen(function* () {
    let ordinal = 0;
    const item = (runId: string, kind: string, id: string, extra: Any = {}) =>
      w.item("wire", runId, kind, id, ++ordinal, extra);
    const files = (count: number) =>
      Array.from({ length: count }, (_, index) => ({
        path: `src/file-${index}.ts`,
        kind: "modified",
        additions: index % 7,
        deletions: index % 3,
      }));
    // A multi-byte character sits on each truncation boundary.
    const long = (unit: string, length: number) => unit.repeat(Math.ceil(length / unit.length));

    yield* w.thread("wire", { worktreePath: "/repo/wire", branch: "main" });
    yield* w.run("wire", "run-x1", 1, "completed");
    yield* item("run-x1", "user_message", "item-x-user", { messageId: "message:x-user" });
    yield* item("run-x1", "run_interrupt_request", "item-x-stop");
    yield* item("run-x1", "command_execution", "item-x-long", {
      input: "cat big.log",
      output: long("line é\n", 40_000),
      exitCode: 0,
    });
    yield* item("run-x1", "command_execution", "item-x-fails", {
      input: "grep x",
      output: "grep: missing.txt: No such file or directory\n",
    });
    yield* item("run-x1", "command_execution", "item-x-exit", {
      input: "false",
      output: "   ",
      exitCode: 1,
    });
    yield* item("run-x1", "command_execution", "item-x-exit-text", {
      input: "make",
      output: "make failed: exit code 2",
      outputIndicatesFailure: false,
    });
    yield* item("run-x1", "dynamic_tool", "item-x-big-string", {
      toolName: "read_file",
      input: `   ${long("word  \t", 20_000)}`,
      output: "",
    });
    yield* item("run-x1", "dynamic_tool", "item-x-big-object", {
      toolName: "search",
      input: {
        query: "x",
        rows: Array.from({ length: 900 }, (_, index) => ({ index, name: `row ${index}` })),
      },
      output: { result: { content: [{ type: "text", text: "found" }] } },
    });
    yield* item("run-x1", "dynamic_tool", "item-x-summary-emoji", {
      toolName: "search",
      input: `${"a".repeat(158)}😀${long("b", 20_000)}`,
    });
    yield* item("run-x1", "dynamic_tool", "item-x-blank", {
      toolName: "search",
      input: " \n ".repeat(6_000),
      output: [],
    });
    yield* item("run-x1", "dynamic_tool", "item-x-team", {
      toolName: "mcp__t3-code__team_queue_add",
      input: { text: long("hand off é ", 20_000) },
      output: { sentMessage: "queued", threadId: "thread:other" },
    });
    yield* item("run-x1", "dynamic_tool", "item-x-team-huge", {
      toolName: "t3-code.TEAM_HANDOFF",
      input: `😀${long("handoff ", 262_200)}é`,
    });
    yield* item("run-x1", "dynamic_tool", "item-x-render", {
      toolName: "html_render",
      input: { html: "<p>x</p>" },
      output: {
        htmlRender: {
          attachmentId: "t-0123abcd-4567-89ab-cdef-0123456789ab",
          title: "Page",
          height: 300,
        },
      },
    });
    yield* item("run-x1", "dynamic_tool", "item-x-no-input", {
      toolName: "team_cancel",
      output: 7,
    });
    yield* item("run-x1", "file_change", "item-x-diff-failed", {
      status: "failed",
      diffStr: long("-é+ü\n", 40_000),
      oldStr: "old",
      newStr: "new",
      changes: [],
    });
    yield* item("run-x1", "file_change", "item-x-diff", {
      diffStr: "+a",
      oldStr: "",
      newStr: "a",
    });
    yield* item("run-x1", "file_change", "item-x-diff-failed-blank", {
      status: "failed",
      diffStr: "  ",
    });
    yield* item("run-x1", "subagent", "item-x-subagent", {
      prompt: `${"p".repeat(32_734)}😀${long("q", 100)}`,
      progress: long("ö", 40_000),
      result: "done",
    });
    yield* item("run-x1", "handoff", "item-x-handoff", {
      contextHandoffId: "handoff-x-done",
      summary: "the summary",
    });
    yield* item("run-x1", "checkpoint", "item-x-checkpoint", {
      checkpointId: "cp-x-big",
      scopeId: "scope-x",
      files: files(250),
    });
    yield* item("run-x1", "checkpoint", "item-x-checkpoint-small", {
      checkpointId: "cp-x-small",
      scopeId: "scope-x",
      files: files(3),
    });
    yield* item("run-x1", "proposed_plan", "item-x-plan", { planId: "plan:x-proposed" });
    yield* item("run-x1", "todo_list", "item-x-todo-old", { planId: "plan:x-todo-old" });
    yield* item("run-x1", "assistant_message", "item-x-answer", { messageId: "message:x-answer" });
    yield* w.run("wire", "run-x2", 2, "waiting", { rootNodeId: "node:x" });
    yield* item("run-x2", "user_message", "item-x2-user", { messageId: "message:x2-user" });
    yield* item("run-x2", "approval_request", "item-x2-approval", {
      nodeId: "node:x",
      status: "waiting",
      completedAt: null,
      requestId: "req-x",
    });
    yield* item("run-x2", "todo_list", "item-x2-todo", { planId: "plan:x-todo-new" });

    yield* w.record("runtime-request.updated", "runtime_request", "wire", {
      id: "req-x",
      nodeId: "node:x",
      kind: "command",
      responseCapability: { type: "live", providerSessionId: "ps-x" },
      createdAt: iso(2),
    });
    yield* w.record("checkpoint.captured", "checkpoint", "wire", {
      id: "cp-x-big",
      threadId: "wire",
      scopeId: "scope-x",
      files: files(250),
    });
    yield* w.record("checkpoint.captured", "checkpoint", "wire", {
      id: "cp-x-small",
      threadId: "wire",
      scopeId: "scope-x",
      ordinalWithinScope: 1,
      files: files(3),
    });
    const handoff = (id: string, status: string, extra: Any = {}) =>
      w.record("context-handoff.updated", "context_handoff", "wire", {
        id,
        threadId: "wire",
        targetRunId: "run-x1",
        status,
        summaryText: `summary of ${id}`,
        history: {
          messages: [],
          coverage: "full",
          omittedItems: 0,
        },
        delivery: { nativeThreadId: "native", status: "injected", itemIds: [] },
        ...extra,
      });
    yield* handoff("handoff-x-done", "superseded");
    yield* handoff("handoff-x-ready", "ready");
    yield* handoff("handoff-x-failed", "failed");
    yield* w.record("plan.updated", "plan", "wire", {
      id: "plan:x-proposed",
      threadId: "wire",
      runId: "run-x1",
      status: "completed",
      markdown: "# The plan",
    });
    yield* w.record("plan.updated", "plan", "wire", {
      id: "plan:x-unseen",
      threadId: "wire",
      runId: "run-x1",
      status: "completed",
      markdown: "# Not in the window",
    });
    yield* w.record("plan.updated", "plan_todo", "wire", {
      id: "plan:x-todo-old",
      threadId: "wire",
      runId: "run-x1",
      status: "completed",
      explanation: "older list",
    });
    yield* w.record("plan.updated", "plan_todo", "wire", {
      id: "plan:x-todo-new",
      threadId: "wire",
      runId: "run-x2",
      status: "completed",
      explanation: "newest list",
    });
    yield* w.record("plan.updated", "plan", "wire", {
      id: "plan:x-active",
      threadId: "wire",
      runId: "run-x1",
      status: "active",
      markdown: "# Active",
    });
    const message = (id: string, runId: string | null, extra: Any = {}) =>
      w.record("message.updated", "message", "wire", {
        id,
        threadId: "wire",
        runId,
        createdAt: iso(1),
        updatedAt: iso(1),
        ...extra,
      });
    yield* message("message:x-user", "run-x1");
    yield* message("message:x-answer", "run-x1", {
      role: "assistant",
      createdBy: "agent",
      creationSource: "provider",
    });
    yield* message("message:x-orphan", null);
    yield* message("message:x2-user", "run-x2");
    yield* message("message:x2-later", "run-x2", {
      role: "assistant",
      createdBy: "agent",
      creationSource: "provider",
    });
    yield* w.events("wire", 3);

    // team: a team session uses the team page policy.
    ordinal = 0;
    yield* w.thread("team", { tags: ["agents-team-session"] });
    yield* w.run("team", "run-tm1", 1, "completed");
    yield* w.item("team", "run-tm1", "user_message", "item-tm-user", ++ordinal);
    for (let index = 1; index <= 90; index++) {
      yield* w.item("team", "run-tm1", "command_execution", `item-tm-cmd-${index}`, ++ordinal);
    }

    // heavy: a team session whose user turns overflow its byte budget.
    ordinal = 0;
    yield* w.thread("heavy", { tags: ["agents-team-session"] });
    for (let turn = 1; turn <= 6; turn++) {
      yield* w.run("heavy", `run-h${turn}`, turn, "completed");
      yield* w.item("heavy", `run-h${turn}`, "user_message", `item-h${turn}-user`, ++ordinal, {
        messageId: `message:h${turn}`,
        text: `${turn} ${"é".repeat(30_000 + turn)}`,
      });
      yield* w.item(
        "heavy",
        `run-h${turn}`,
        "assistant_message",
        `item-h${turn}-answer`,
        ++ordinal,
        {
          messageId: `message:h${turn}-answer`,
        },
      );
    }
  });

// Threads long enough to page through with `getThreadHistoryPage`.
const buildHistoryWorld = (w: World) =>
  Effect.gen(function* () {
    let ordinal = 0;
    const item = (
      threadId: string,
      runId: string | null,
      kind: string,
      id: string,
      extra: Any = {},
    ) => w.item(threadId, runId, kind, id, ++ordinal, extra);
    const user = (threadId: string, runId: string, id: string, extra: Any = {}) =>
      item(threadId, runId, "user_message", id, { messageId: `message:${id}`, ...extra });
    const assistant = (threadId: string, runId: string, id: string) =>
      item(threadId, runId, "assistant_message", id, { messageId: `message:${id}` });

    // chat: 45 user turns of a user message, reasoning, a command and an answer. Older pages stop
    // at 20 user turns, and `conversationOnly` drops the work rows. Turn 7's command failed with
    // output, turn 30 is a wake turn started by a notification, and turn 43 holds a subagent, a
    // handoff, a failed edit and a checkpoint.
    yield* w.thread("chat", {});
    yield* w.record("node.updated", "node", "chat", {
      id: "node:chat-a",
      threadId: "chat",
      runId: "run-chat-43",
      rootNodeId: "node:chat-a",
      startedAt: iso(3),
    });
    for (let turn = 1; turn <= 45; turn++) {
      const runId = `run-chat-${turn}`;
      yield* w.run("chat", runId, turn, "completed");
      if (turn === 30) {
        yield* item("chat", runId, "notification", `item-chat-${turn}-wake`);
      } else {
        yield* user("chat", runId, `item-chat-${turn}-user`);
      }
      yield* item("chat", runId, "reasoning", `item-chat-${turn}-think`);
      yield* item(
        "chat",
        runId,
        "command_execution",
        `item-chat-${turn}-cmd`,
        turn === 7 ? { exitCode: 1, output: "boom\n" } : {},
      );
      if (turn === 43) {
        yield* item("chat", runId, "subagent", "item-chat-43-subagent", {
          subagentId: "node:chat-sub",
        });
        yield* item("chat", runId, "handoff", "item-chat-43-handoff", { summary: "so far" });
        yield* item("chat", runId, "file_change", "item-chat-43-edit", {
          status: "failed",
          diffStr: "-a\n+b\n",
          oldStr: "a",
          newStr: "b",
        });
        yield* item("chat", runId, "checkpoint", "item-chat-43-checkpoint");
      }
      yield* assistant("chat", runId, `item-chat-${turn}-answer`);
    }
    yield* w.record("subagent.updated", "subagent", "chat", {
      id: "node:chat-sub",
      threadId: "chat",
      runId: "run-chat-43",
      parentNodeId: "node:chat-a",
      providerThreadId: "pt-chat-sub",
      startedAt: iso(4),
    });
    yield* w.events("chat", 3);

    // agent: one run of 170 answers and no user turn, so pages stop at 75 rows. Its stop request
    // comes first and its interrupt result last, on different pages.
    yield* w.thread("agent", {});
    yield* w.run("agent", "run-agent", 1, "completed");
    yield* item("agent", "run-agent", "run_interrupt_request", "item-agent-stop");
    for (let index = 1; index <= 170; index++) {
      yield* assistant("agent", "run-agent", `item-agent-${index}`);
    }
    yield* item("agent", "run-agent", "run_interrupt_result", "item-agent-steer");

    // hwork: completed runs whose work folds into deferred groups, and a running run.
    yield* w.thread("hwork", {});
    yield* w.run("hwork", "run-hw1", 1, "completed");
    yield* user("hwork", "run-hw1", "item-hw1-user");
    for (let index = 1; index <= 160; index++) {
      yield* item("hwork", "run-hw1", "command_execution", `item-hw1-cmd-${index}`);
    }
    yield* assistant("hwork", "run-hw1", "item-hw1-answer");
    yield* w.run("hwork", "run-hw2", 2, "completed");
    yield* user("hwork", "run-hw2", "item-hw2-user");
    for (let index = 1; index <= 155; index++) {
      yield* item("hwork", "run-hw2", "reasoning", `item-hw2-think-${index}`);
    }
    yield* user("hwork", "run-hw2", "item-hw2-steer", { inputIntent: "steer" });
    for (let index = 1; index <= 3; index++) {
      yield* item("hwork", "run-hw2", "file_change", `item-hw2-edit-${index}`);
    }
    yield* assistant("hwork", "run-hw2", "item-hw2-answer");
    yield* w.run("hwork", "run-hw3", 3, "running");
    yield* w.attempt("hwork", "run-hw3", "attempt-hw3", 1, { status: "running" });
    yield* user("hwork", "run-hw3", "item-hw3-user");
    yield* item("hwork", "run-hw3", "command_execution", "item-hw3-cmd");
    yield* w.events("hwork", 2);

    // hsrc, hf1 (a run fork of hsrc) and hf2 (a run fork of hf1): two levels of inherited turns.
    yield* w.thread("hsrc", {});
    for (let turn = 1; turn <= 25; turn++) {
      const runId = `run-hsrc-${turn}`;
      yield* w.run("hsrc", runId, turn, "completed");
      yield* user("hsrc", runId, `item-hsrc-${turn}-user`);
      yield* item("hsrc", runId, "reasoning", `item-hsrc-${turn}-think`);
      yield* assistant("hsrc", runId, `item-hsrc-${turn}-answer`);
    }
    yield* w.thread("hf1", {
      createdAt: iso(400),
      forkedFrom: runFork("hsrc", "run-hsrc-20"),
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "hsrc" },
    });
    for (let turn = 1; turn <= 12; turn++) {
      const runId = `run-hf1-${turn}`;
      yield* w.run("hf1", runId, turn, "completed");
      yield* user("hf1", runId, `item-hf1-${turn}-user`);
      yield* item("hf1", runId, "reasoning", `item-hf1-${turn}-think`);
      yield* assistant("hf1", runId, `item-hf1-${turn}-answer`);
    }
    yield* w.thread("hf2", {
      createdAt: iso(500),
      forkedFrom: runFork("hf1", "run-hf1-8"),
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "hsrc" },
    });
    for (let turn = 1; turn <= 6; turn++) {
      const runId = `run-hf2-${turn}`;
      yield* w.run("hf2", runId, turn, "completed");
      yield* user("hf2", runId, `item-hf2-${turn}-user`);
      yield* item("hf2", runId, "reasoning", `item-hf2-${turn}-think`);
      yield* assistant("hf2", runId, `item-hf2-${turn}-answer`);
    }
    yield* w.events("hf2", 1);

    // hgone: a deleted thread.
    yield* w.thread("hgone", {});
    yield* w.run("hgone", "run-hgone", 1, "completed");
    yield* user("hgone", "run-hgone", "item-hgone-user");
    yield* w.threadEvent("hgone", "thread.deleted", { updatedAt: iso(3), deletedAt: iso(3) });
  });

const quote = (value: unknown): string => {
  if (value === null || value === undefined) return "NULL";
  if (typeof value === "number" || typeof value === "bigint") return String(value);
  if (value instanceof Uint8Array) return `X'${Buffer.from(value).toString("hex")}'`;
  return `'${String(value).replaceAll("'", "''")}'`;
};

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
  // The metadata row is stamped by SQLite's own clock, and no projection read uses it.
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

type WindowOptions = {
  rowLimit: number;
  userTurnLimit?: number;
  deferWork?: boolean;
  anchorItemId?: string;
  anchorThreadId?: string;
  requiredRunId?: string;
};

// `getThreadProjection(threadId)`, or `getThreadSnapshotWindow(threadId, window)` encoded as
// `{ schemaVersion, snapshotSequence, projection }`. "wire" is `projectThreadProjectionForWire` of
// `getThreadProjection`; "rpc" is what the `orchestration.getThreadProjection` handler in
// `apps/server/src/ws.ts` sends: the snapshot window, projected for the wire and bounded.
const readCase = (store: any, threadId: string, window?: WindowOptions | "wire" | "rpc") =>
  Effect.gen(function* () {
    const exit = yield* Effect.exit(
      window === undefined || window === "wire"
        ? store.getThreadProjection(threadId)
        : window === "rpc"
          ? store.getThreadSnapshotWindow(threadId, {
              rowLimit: Paging.THREAD_HISTORY_SNAPSHOT_ROW_LIMIT,
            })
          : store.getThreadSnapshotWindow(threadId, window),
    );
    if (Exit.isSuccess(exit)) {
      if (window === undefined) return encodeProjection(exit.value);
      if (window === "wire")
        return encodeProjection(Wire.projectThreadProjectionForWire(exit.value));
      if (window === "rpc") {
        const snapshot = exit.value as Any;
        return encodeProjection(
          Paging.buildBoundedThreadProjection({
            projection: Wire.projectThreadProjectionForWire(snapshot.projection),
            snapshotSequence: snapshot.snapshotSequence,
          }).projection,
        );
      }
      const snapshot = exit.value as Any;
      return {
        schemaVersion: snapshot.schemaVersion,
        snapshotSequence: snapshot.snapshotSequence,
        projection: encodeProjection(snapshot.projection),
      };
    }
    const error = Cause.squash(exit.cause) as Any;
    if (
      error?._tag !== "ProjectionStoreThreadNotFoundError" &&
      error?._tag !== "ProjectionStoreReadError"
    ) {
      return yield* Effect.die(error);
    }
    if (window === "rpc") {
      // As `ws.ts` maps the orchestrator's `OrchestratorProjectionError`.
      return {
        error: encodeRpcError(
          new contracts.OrchestrationV2GetThreadProjectionError({
            threadId,
            message: `Failed to load orchestration V2 thread ${threadId}`,
            cause: new Orchestrator.OrchestratorProjectionError({ threadId, cause: error }),
          }),
        ),
      };
    }
    return { error: error._tag, threadId: error.threadId };
  });

type Case = readonly [string, string] | readonly [string, string, WindowOptions | "wire" | "rpc"];

// The wire projection and the RPC answer of each thread.
const wired = (threadIds: ReadonlyArray<string>): ReadonlyArray<Case> =>
  threadIds.flatMap((threadId): ReadonlyArray<Case> => [
    [`wire_${threadId}`, threadId, "wire"],
    [`rpc_${threadId}`, threadId, "rpc"],
  ]);

const recordWorld = (
  name: string,
  build: (w: World) => any,
  cases: ReadonlyArray<Case>,
  history: ReadonlyArray<readonly [string, HistoryRequest]> = [],
) =>
  Effect.gen(function* () {
    const store = yield* ProjectionStore.ProjectionStoreV2;
    yield* build(world(store));
    const { ddl, data } = yield* dumpDatabase;
    NodeFS.writeFileSync(NodePath.join(outDir, "schema.sql"), `${ddl}\n`);
    NodeFS.writeFileSync(NodePath.join(outDir, `${name}.sql`), `${data}\n`);
    for (const [caseName, threadId, window] of cases) {
      const output = yield* readCase(store, threadId, window);
      NodeFS.writeFileSync(
        NodePath.join(outDir, `${caseName}.json`),
        `${JSON.stringify(output)}\n`,
      );
    }
    for (const [caseName, request] of history) yield* recordHistory(store, caseName, request);
  }).pipe(
    Effect.provide(ProjectionStore.layer.pipe(Layer.provideMerge(SqlitePersistence.layerMemory))),
  );

const unionKinds = new Set(
  contracts.OrchestrationV2TurnItem.members.map((member: any) => member.fields.type.literal),
);
if (unionKinds.size !== TURN_ITEM_KINDS.length || TURN_ITEM_KINDS.some((k) => !unionKinds.has(k))) {
  throw new Error(`turn item kinds changed: ${[...unionKinds].join(", ")}`);
}

// `getThreadSnapshotWindow` options: the snapshot row limit, small ones, and the WebSocket
// snapshot's user-turn window with deferred work.
const SNAPSHOT_ROWS = Paging.THREAD_HISTORY_SNAPSHOT_ROW_LIMIT;
const USER_TURNS = Paging.THREAD_HISTORY_PAGE_POLICY.maxUserTurns;
const windows = (caseName: string, threadId: string): ReadonlyArray<Case> => [
  [`window_${caseName}_rows_1`, threadId, { rowLimit: 1 }],
  [`window_${caseName}_rows_5`, threadId, { rowLimit: 5 }],
  [`window_${caseName}_rows_snapshot`, threadId, { rowLimit: SNAPSHOT_ROWS }],
  [
    `window_${caseName}_turns`,
    threadId,
    { rowLimit: SNAPSHOT_ROWS, userTurnLimit: USER_TURNS, deferWork: true },
  ],
];

// `getThreadHistoryPage(threadId, cursor, throughEntryId, conversationOnly, workMode)`, each page
// encoded as `{ snapshotSequence, items, nextCursor, hasMoreHistory, subagents? }` with the rows
// and subagents encoded on their own (the response schema's ID table is a wire concern), or the
// error.
const encodeProjectedRow = Schema.encodeSync(
  Schema.toCodecJson(contracts.OrchestrationV2ProjectedTurnItem),
);
const encodeSubagent = Schema.encodeSync(Schema.toCodecJson(contracts.OrchestrationV2Subagent));

type HistoryRequest = {
  threadId: string;
  cursor?: string;
  throughEntryId?: string;
  conversationOnly?: boolean;
  workMode?: "deferred" | "work";
  /** Follow `nextCursor` to the start of the history. */
  walk?: boolean;
};

const readHistoryPage = (store: any, request: HistoryRequest, cursor: string) =>
  Effect.gen(function* () {
    const exit = yield* Effect.exit(
      store.getThreadHistoryPage(
        request.threadId,
        cursor,
        request.throughEntryId,
        request.conversationOnly,
        request.workMode,
      ),
    );
    if (Exit.isSuccess(exit)) {
      const page = exit.value as Any;
      return {
        snapshotSequence: page.snapshotSequence,
        items: page.items.map(encodeProjectedRow),
        nextCursor: page.nextCursor,
        hasMoreHistory: page.hasMoreHistory,
        ...(page.subagents === undefined ? {} : { subagents: page.subagents.map(encodeSubagent) }),
      } as Any;
    }
    const error = Cause.squash(exit.cause) as Any;
    if (
      error?._tag !== "ProjectionStoreThreadNotFoundError" &&
      error?._tag !== "ProjectionStoreReadError"
    ) {
      return yield* Effect.die(error);
    }
    return { error: error._tag, threadId: error.threadId } as Any;
  });

// A cursor past the newest row: by position, since it names no row, so the first page is the
// newest one.
const endCursor = (threadId: string) =>
  Paging.encodeThreadHistoryCursor({
    snapshotSequence: 0,
    sourceThreadId: threadId,
    sourceItemId: "history-end",
    position: 1_000_000,
  });

const recordHistory = (
  store: any,
  caseName: string,
  request: HistoryRequest,
): Effect.Effect<ReadonlyArray<Any>> =>
  Effect.gen(function* () {
    const pages: Array<{ cursor: string; page: Any }> = [];
    let cursor: string | null = request.cursor ?? endCursor(request.threadId);
    while (cursor !== null && pages.length < 40) {
      const page: Any = yield* readHistoryPage(store, request, cursor);
      pages.push({ cursor, page });
      cursor = request.walk === true && page.hasMoreHistory === true ? page.nextCursor : null;
    }
    const { walk: _walk, cursor: _cursor, ...inputs } = request;
    NodeFS.writeFileSync(
      NodePath.join(outDir, `history_${caseName}.json`),
      `${JSON.stringify({ ...inputs, pages })}\n`,
    );
    return pages.map((entry) => entry.page);
  });

// Pages of a thread whose rows `statements` change first. Only the ids of the rows are recorded.
const recordChangedHistory = (
  store: any,
  statements: ReadonlyArray<string>,
  request: HistoryRequest,
) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    for (const statement of statements) yield* sql.unsafe(statement);
    const pages: Array<{ cursor: string; page: Any }> = [];
    let cursor: string | null = request.cursor ?? endCursor(request.threadId);
    while (cursor !== null) {
      const page: Any = yield* readHistoryPage(store, request, cursor);
      const items = page.items?.map((row: Any) => row.sourceItemId);
      pages.push({ cursor, page: items === undefined ? page : { ...page, items } });
      cursor = request.walk === true && page.hasMoreHistory === true ? page.nextCursor : null;
    }
    return { threadId: request.threadId, statements, pages };
  });

const writeChangedHistory = (caseName: string, reads: ReadonlyArray<Any>) =>
  NodeFS.writeFileSync(
    NodePath.join(outDir, `history_${caseName}.json`),
    `${JSON.stringify(reads)}\n`,
  );

const recordHistoryWorld = Effect.gen(function* () {
  const store = yield* ProjectionStore.ProjectionStoreV2;
  yield* buildHistoryWorld(world(store));
  const { data } = yield* dumpDatabase;
  NodeFS.writeFileSync(NodePath.join(outDir, "history.sql"), `${data}\n`);
  for (const [threadId, name] of [
    ["chat", "chat"],
    ["agent", "agent"],
    ["hf2", "fork_two_levels"],
    ["hf1", "fork"],
  ] as const) {
    for (const conversationOnly of [false, true]) {
      yield* recordHistory(store, `${name}${conversationOnly ? "_conversation" : ""}`, {
        threadId,
        conversationOnly,
        walk: true,
      });
    }
  }
  yield* recordHistory(store, "chat_websocket", {
    threadId: "chat",
    conversationOnly: true,
    workMode: "deferred",
    walk: true,
  });
  // From the start forward: jumps whose page reaches back to a target entry. Entries are message
  // ids, or item ids for rows that have none; a user message's item id is not its entry id.
  for (const target of [
    "message:item-chat-1-user",
    "message:item-chat-5-user",
    "item-chat-12-cmd",
    "message:item-chat-24-user",
    "item-chat-30-wake",
    "message:item-chat-44-answer",
    "item-chat-1-user",
  ]) {
    for (const conversationOnly of [false, true]) {
      yield* recordHistory(
        store,
        `chat_through_${target.replace(/[^a-z0-9]+/g, "_")}${conversationOnly ? "_conversation" : ""}`,
        { threadId: "chat", throughEntryId: target, conversationOnly },
      );
    }
  }
  yield* recordHistory(store, "fork_two_levels_through_source", {
    threadId: "hf2",
    throughEntryId: "message:item-hsrc-3-user",
    walk: true,
  });
  // Deferred work: the folded walk, then each folded group read through its own cursor.
  const folded = yield* recordHistory(store, "work_deferred", {
    threadId: "hwork",
    workMode: "deferred",
    walk: true,
  });
  yield* recordHistory(store, "work_plain", { threadId: "hwork", walk: true });
  yield* recordHistory(store, "work_deferred_conversation", {
    threadId: "hwork",
    workMode: "deferred",
    conversationOnly: true,
    walk: true,
  });
  const anchors = folded.flatMap((page) =>
    (page.items ?? []).filter((row: Any) => row.item.deferredWork !== undefined),
  );
  for (const [index, anchor] of anchors.entries()) {
    yield* recordHistory(store, `work_group_${index + 1}`, {
      threadId: "hwork",
      cursor: anchor.item.deferredWork.cursor,
      throughEntryId: anchor.sourceItemId,
      workMode: "work",
      walk: true,
    });
  }
  // Errors.
  yield* recordHistory(store, "missing_thread", { threadId: "hmissing" });
  yield* recordHistory(store, "deleted_thread", { threadId: "hgone" });
  yield* recordHistory(store, "invalid_cursor", { threadId: "chat", cursor: "bm90IGpzb24" });
  yield* recordHistory(store, "work_without_anchor_row", {
    threadId: "hwork",
    throughEntryId: "item-hw-nosuch",
    workMode: "work",
  });
  // A row that Node cannot decode fails only the page that holds it.
  writeChangedHistory("unreadable_row", [
    yield* recordChangedHistory(
      store,
      [
        `UPDATE orchestration_v2_projection_turn_items
         SET payload_json = json_remove(payload_json, '$.text')
         WHERE turn_item_id = 'item-chat-1-user'`,
      ],
      { threadId: "chat", walk: true },
    ),
  ]);
  // The longest newest answer that leaves the page whole, and one byte more.
  const texts = (unit: string, length: number, where: string) =>
    `UPDATE orchestration_v2_projection_turn_items
     SET payload_json = json_set(payload_json, '$.text', replace(hex(zeroblob(${length})), '00', '${unit}'))
     WHERE ${where}`;
  const budget = (length: number) =>
    recordChangedHistory(
      store,
      [
        texts("é", 30_000, "thread_id = 'chat' AND type = 'assistant_message'"),
        texts("x", length, "turn_item_id = 'item-chat-44-answer'"),
      ],
      { threadId: "chat" },
    );
  const rows = (read: Any): number => read.pages[0].page.items.length;
  const whole = rows(yield* budget(1));
  let fits = 1;
  let splits = 60_000;
  if (rows(yield* budget(splits)) === whole) throw new Error("the byte budget cuts nothing");
  while (splits - fits > 1) {
    const middle = Math.floor((fits + splits) / 2);
    if (rows(yield* budget(middle)) === whole) fits = middle;
    else splits = middle;
  }
  writeChangedHistory("byte_budget", [yield* budget(fits), yield* budget(splits)]);
}).pipe(
  Effect.provide(ProjectionStore.layer.pipe(Layer.provideMerge(SqlitePersistence.layerMemory))),
);

// A run or an attempt that Node cannot decode, in a world of its own: the store keeps the index of
// a thread it has read, and would answer from it.
const recordUnreadableRuns = Effect.gen(function* () {
  const store = yield* ProjectionStore.ProjectionStoreV2;
  yield* buildHistoryWorld(world(store));
  const unreadableRun = (threadId: string) =>
    `UPDATE orchestration_v2_projection_runs
     SET payload_json = json_remove(payload_json, '$.requestedAt')
     WHERE thread_id = '${threadId}' AND ordinal = 1`;
  const cursorOn = (threadId: string, itemId: string) =>
    Paging.encodeThreadHistoryCursor({
      snapshotSequence: 0,
      sourceThreadId: threadId,
      sourceItemId: itemId,
      position: 1_000_000,
    });
  const chat = [unreadableRun("chat")];
  const source = [unreadableRun("hsrc")];
  writeChangedHistory("unreadable_run", [
    yield* recordChangedHistory(store, chat, {
      threadId: "chat",
      cursor: cursorOn("chat", "item-chat-30-wake"),
    }),
    yield* recordChangedHistory(store, chat, { threadId: "chat" }),
    yield* recordChangedHistory(
      store,
      [
        `UPDATE orchestration_v2_projection_run_attempts
         SET payload_json = json_remove(payload_json, '$.reason')
         WHERE thread_id = 'hwork'`,
      ],
      { threadId: "hwork", cursor: cursorOn("hwork", "item-hw3-cmd") },
    ),
    yield* recordChangedHistory(store, source, { threadId: "hf1" }),
    yield* recordChangedHistory(store, source, { threadId: "hf2" }),
  ]);
}).pipe(
  Effect.provide(ProjectionStore.layer.pipe(Layer.provideMerge(SqlitePersistence.layerMemory))),
);

const program = Effect.gen(function* () {
  yield* recordWorld("world", buildLocalWorld, [
    ["plain", "plain"],
    ["side_chat", "side"],
    ["rolled_back", "rolled"],
    ["pending_requests", "pending"],
    ["node_fork", "nodefork"],
    ["provider_thread_fork", "ptfork"],
    ["rejected_item", "broken"],
    ["missing_thread", "missing"],
    ...windows("plain", "plain"),
    ["window_pending_rows_1", "pending", { rowLimit: 1 }],
    ["window_rolled_back_rows_5", "rolled", { rowLimit: 5 }],
    ["window_plain_anchor", "plain", { rowLimit: 5, anchorItemId: "item-plain-checkpoint" }],
    ["window_missing_thread", "missing", { rowLimit: 5 }],
    ["window_rejected_item", "broken", { rowLimit: 5 }],
    ...wired(["plain", "side", "rolled", "pending", "nodefork", "ptfork", "broken", "missing"]),
  ]);
  yield* recordWorld("forks", buildForkWorld, [
    ["run_fork", "f1"],
    ["run_fork_two_levels", "f2"],
    ["fork_run_rolled_back_before_fork", "fbefore"],
    ["fork_run_rolled_back_after_fork", "fafter"],
    ["fork_of_deleted_source", "fdeleted"],
    ["fork_run_missing", "fnorun"],
    ["fork_source_missing", "fmissing"],
    ["fork_source_rejected", "fbadsrc"],
    ["fork_cycle_c1", "c1"],
    ["fork_cycle_c2", "c2"],
    ["fork_of_itself", "self"],
    ...windows("run_fork_two_levels", "f2"),
    ...windows("run_fork", "f1"),
    ["window_fork_anchor_in_source", "f2", { rowLimit: 5, anchorItemId: "item-f1-1" }],
    ["window_fork_anchor_two_levels_up", "f2", { rowLimit: 5, anchorItemId: "item-src-4" }],
    [
      "window_fork_anchor_given_thread",
      "f2",
      { rowLimit: 5, anchorItemId: "item-src-1", anchorThreadId: "src" },
    ],
    ["window_fork_anchor_local", "f2", { rowLimit: 1, anchorItemId: "item-f2-1" }],
    ["window_fork_counts_inherited_rows", "fturns", { rowLimit: SNAPSHOT_ROWS, userTurnLimit: 10 }],
    ["window_fork_counts_inherited_rows_small", "fturns", { rowLimit: 5, userTurnLimit: 10 }],
    ["window_fork_local_page_without_turns", "fquiet", { rowLimit: 5, userTurnLimit: 10 }],
    ["window_fork_cycle", "c1", { rowLimit: 5 }],
    ["window_fork_of_deleted_source", "fdeleted", { rowLimit: 5 }],
    ["window_deleted_thread", "gone", { rowLimit: 5 }],
    ["window_fork_source_missing", "fmissing", { rowLimit: 5 }],
    ["window_fork_source_rejected", "fbadsrc", { rowLimit: 5 }],
    ["window_fork_run_rolled_back_after_fork", "fafter", { rowLimit: 5 }],
    ...wired(["f1", "f2", "fbefore", "fafter", "fdeleted", "fnorun", "fmissing", "fbadsrc"]),
    ...wired(["c1", "self", "fturns", "fquiet", "gone"]),
  ]);
  yield* recordWorld(
    "work",
    buildWorkWorld,
    [
      ...windows("work", "work"),
      [
        "window_work_turns_rows_5",
        "work",
        { rowLimit: 5, userTurnLimit: USER_TURNS, deferWork: true },
      ],
      [
        "window_work_turns_rows_1",
        "work",
        { rowLimit: 1, userTurnLimit: USER_TURNS, deferWork: true },
      ],
      [
        "window_work_turns_without_deferring",
        "work",
        { rowLimit: SNAPSHOT_ROWS, userTurnLimit: USER_TURNS },
      ],
      ...windows("inline", "inline"),
      [
        "window_inline_turns_rows_5",
        "inline",
        { rowLimit: 5, userTurnLimit: USER_TURNS, deferWork: true },
      ],
      ...windows("turns", "turns"),
      [
        "window_turns_anchor",
        "turns",
        { rowLimit: 5, userTurnLimit: USER_TURNS, anchorItemId: "item-t6-cmd-1", deferWork: true },
      ],
      ...wired(["turns"]),
      ["rpc_work", "work", "rpc"],
      ["rpc_inline", "inline", "rpc"],
    ],
    [["inline", { threadId: "inline", workMode: "deferred", walk: true }]],
  );
  yield* recordWorld(
    "wire",
    buildWireWorld,
    [...wired(["wire", "team"]), ["rpc_heavy", "heavy", "rpc"]],
    [["wire", { threadId: "wire", walk: true }]],
  );
  yield* recordHistoryWorld;
  yield* recordUnreadableRuns;
});

Effect.runPromise(program).then(
  () => console.log("done", outDir),
  (error: unknown) => {
    console.error(error);
    process.exit(1);
  },
);
