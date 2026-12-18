// Regenerates rust/fixtures/golden/shell_snapshot: builds a world in a database made by the real
// migrations, then records the DDL, the rows, and ProjectionStoreV2.getShellSnapshot's output.
// Copy this file to apps/server/o38-gen.mts, then from apps/server:
//   node o38-gen.mts ../../rust/fixtures/golden/shell_snapshot
// and format the output with `vp fmt rust/fixtures/golden/shell_snapshot`.
import * as fs from "node:fs";
import * as path from "node:path";

import {
  OrchestrationV2ArchivedShellSnapshot,
  OrchestrationV2OlderSettledThreadsPage,
  OrchestrationV2ThreadFamily,
  OrchestrationV2ThreadShell,
  OrchestrationV2ThreadShellSnapshot,
} from "@ortres/contracts";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";
import * as SqlClient from "effect/sql/SqlClient";

import * as SqlitePersistence from "./src/persistence/Sqlite.ts";
import * as ProjectionStore from "./src/orchestration-v2/ProjectionStore.ts";
import {
  loadOlderSettledThreadsPage,
  loadShellSnapshotParts,
} from "./src/orchestration-v2/ShellStream.ts";
import * as OrchestrationEventStore from "./src/persistence/OrchestrationEventStore.ts";

const outDir = process.argv[2] ?? "out";
fs.mkdirSync(outDir, { recursive: true });

const encodeSnapshot = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadShellSnapshot));
const encodeShell = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadShell));
const encodeFamily = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ThreadFamily));
const encodeOlderPage = Schema.encodeSync(
  Schema.toCodecJson(OrchestrationV2OlderSettledThreadsPage),
);
const encodeArchived = Schema.encodeSync(Schema.toCodecJson(OrchestrationV2ArchivedShellSnapshot));

const T0 = Date.parse("2026-01-01T00:00:00.000Z");
const at = (minutes: number) => DateTime.makeUnsafe(T0 + minutes * 60_000);
const iso = (minutes: number) => new Date(T0 + minutes * 60_000).toISOString();

let eventCounter = 0;
const eventId = () => `event:${++eventCounter}`;

type Any = Record<string, any>;

const world = (store: ProjectionStore.ProjectionStoreV2["Service"]) => {
  const apply = (event: Any) =>
    store.apply({ id: eventId(), occurredAt: at(0), ...event } as never);

  const threadBase = (id: string, overrides: Any = {}): Any => ({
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
    createdAt: at(0),
    updatedAt: at(0),
    archivedAt: null,
    settledOverride: null,
    settledAt: null,
    lastVisitedAt: null,
    deletedAt: null,
    ...overrides,
  });

  const thread = (id: string, overrides: Any = {}) =>
    apply({ type: "thread.created", threadId: id, payload: threadBase(id, overrides) });

  const finalThread = (id: string, type: string, overrides: Any) =>
    apply({
      type,
      threadId: id,
      occurredAt: overrides.updatedAt,
      payload: threadBase(id, overrides),
    });

  const run = (threadId: string, id: string, ordinal: number, status: string, extra: Any = {}) =>
    apply({
      type: "run.created",
      threadId,
      runId: id,
      payload: {
        id,
        threadId,
        ordinal,
        providerInstanceId: "codex",
        modelSelection: { instanceId: "codex", model: "gpt-5" },
        providerThreadId: null,
        userMessageId: `message:${id}`,
        rootNodeId: null,
        activeAttemptId: null,
        status,
        requestedAt: at(ordinal),
        startedAt: status === "queued" ? null : at(ordinal),
        completedAt: ["completed", "failed", "cancelled", "interrupted", "rolled_back"].includes(
          status,
        )
          ? at(ordinal + 1)
          : null,
        checkpointId: null,
        contextHandoffId: null,
        ...extra,
      },
    });

  const itemBase = (threadId: string, runId: string | null, id: string, ordinal: number): Any => ({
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
    startedAt: at(ordinal),
    completedAt: at(ordinal),
    updatedAt: at(ordinal),
  });

  const item = (threadId: string, runId: string | null, id: string, ordinal: number, fields: Any) =>
    apply({
      type: "turn-item.updated",
      threadId,
      ...(runId === null ? {} : { runId }),
      payload: { ...itemBase(threadId, runId, id, ordinal), ...fields },
    });

  const userItem = (
    threadId: string,
    runId: string | null,
    id: string,
    ordinal: number,
    extra: Any = {},
  ) =>
    item(threadId, runId, id, ordinal, {
      type: "user_message",
      createdBy: "user",
      creationSource: "web",
      messageId: `message:${id}`,
      inputIntent: "turn_start",
      text: `hello ${id}`,
      attachments: [],
      ...extra,
    });

  const assistantItem = (threadId: string, runId: string | null, id: string, ordinal: number) =>
    item(threadId, runId, id, ordinal, {
      type: "assistant_message",
      messageId: `message:${id}`,
      text: `answer ${id}`,
      streaming: false,
    });

  const message = (
    threadId: string,
    runId: string | null,
    id: string,
    minutes: number,
    extra: Any = {},
  ) =>
    apply({
      type: "message.updated",
      threadId,
      payload: {
        createdBy: "user",
        creationSource: "web",
        id,
        threadId,
        runId,
        nodeId: null,
        role: "user",
        text: `text of ${id}`,
        attachments: [],
        streaming: false,
        createdAt: at(minutes),
        updatedAt: at(minutes),
        ...extra,
      },
    });

  const providerThread = (
    appThreadId: string | null,
    id: string,
    instance: string,
    minutes: number,
    extra: Any = {},
  ) =>
    apply({
      type: "provider-thread.updated",
      threadId: appThreadId ?? "orphan",
      payload: {
        id,
        driver: instance,
        providerInstanceId: instance,
        providerSessionId: null,
        appThreadId,
        ownerNodeId: null,
        nativeThreadRef: null,
        nativeConversationHeadRef: null,
        status: "idle",
        firstRunOrdinal: null,
        lastRunOrdinal: null,
        handoffIds: [],
        forkedFrom: null,
        createdAt: at(minutes),
        updatedAt: at(minutes),
        ...extra,
      },
    });

  const runtimeRequest = (
    threadId: string,
    id: string,
    kind: string,
    minutes: number,
    extra: Any = {},
  ) =>
    apply({
      type: "runtime-request.updated",
      threadId,
      payload: {
        id,
        nodeId: `node:${id}`,
        providerTurnId: null,
        nativeRequestRef: null,
        kind,
        status: "pending",
        responseCapability: { type: "message" },
        createdAt: at(minutes),
        resolvedAt: null,
        ...extra,
      },
    });

  return {
    apply,
    thread,
    finalThread,
    run,
    item,
    userItem,
    assistantItem,
    message,
    providerThread,
    runtimeRequest,
    itemBase,
  };
};

type World = ReturnType<typeof world>;

const insertEvents = (count: number, extra: number) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    for (let index = 1; index <= count + extra; index++) {
      const thread = index <= count;
      yield* sql`INSERT INTO orchestration_events (event_id, aggregate_kind, stream_id, stream_version,
        event_type, occurred_at, command_id, causation_event_id, correlation_id, actor_kind, payload_json,
        metadata_json, application_event_version)
        VALUES (${`seq:${index}`}, ${thread ? "thread" : "project"}, ${`stream:${index}`}, ${index},
        ${"thread.meta-updated"}, ${iso(index)}, NULL, NULL, NULL, 'server', '{}', '{}', ${thread ? 2 : 1})`;
    }
  });

// World 1: threads a-h.
const buildWorld1 = (w: World) =>
  Effect.gen(function* () {
    // a: two provider threads (claudeAgent first, then codex with the goal), three items.
    yield* w.thread("a", { worktreePath: "/repo/wt-a", branch: "feature/a" });
    yield* w.run("a", "run-a1", 1, "completed");
    yield* w.userItem("a", "run-a1", "item-a1", 1);
    yield* w.assistantItem("a", "run-a1", "item-a2", 2);
    yield* w.item("a", "run-a1", "item-a3", 3, {
      type: "command_execution",
      input: "ls",
      output: "file",
      exitCode: 0,
    });
    yield* w.message("a", "run-a1", "message:run-a1", 1);
    yield* w.providerThread("a", "pt-a-claude", "claudeAgent", 1);
    yield* w.providerThread("a", "pt-a-codex", "codex", 2, {
      goal: { objective: "Ship the fix", status: "active", tokensUsed: 120 },
    });

    // d: the parent of subagent b, with a link card and background work.
    yield* w.thread("d", { projectId: "project:one" });
    yield* w.run("d", "run-d1", 1, "completed", { rootNodeId: "node-d" });
    yield* w.message("d", "run-d1", "message:run-d1", 1);
    yield* w.userItem("d", "run-d1", "item-d1", 1);
    yield* w.assistantItem("d", "run-d1", "item-d2", 2);
    yield* w.providerThread("d", "pt-d-codex", "codex", 1);
    yield* w.providerThread("d", "pt-d-claude", "claudeAgent", 2, {
      pendingBackgroundTasks: [
        { taskId: "bg-9", kind: "background_task", description: "  Indexing repo  " },
      ],
    });
    yield* w.item("d", "run-d1", "id1", 3, {
      type: "link_request",
      nodeId: "node-d",
      status: "waiting",
      completedAt: null,
      reason: "Link the build box",
      linkStatus: "pending",
    });
    yield* w.item("d", "run-d1", "bash-7", 4, {
      type: "command_execution",
      status: "running",
      completedAt: null,
      title: "Dev server",
      input: "pnpm dev",
    });
    yield* w.item("d", "run-d1", "sa-x", 5, {
      type: "subagent",
      status: "running",
      completedAt: null,
      providerThreadId: "pt-d-claude",
      subagentId: "node-sa-x",
      origin: "provider_native",
      driver: "claudeAgent",
      providerInstanceId: "claudeAgent",
      childThreadId: "b",
      prompt: "Look into the flaky test",
      result: null,
    });
    yield* w.item("d", "run-d1", "item-d6", 6, {
      type: "reasoning",
      text: "thinking",
      streaming: false,
    });

    // b: the subagent child of d.
    yield* w.thread("b", {
      createdBy: "agent",
      creationSource: "provider",
      lineage: { parentThreadId: "d", relationshipToParent: "subagent", rootThreadId: "d" },
    });
    yield* w.run("b", "run-b1", 1, "completed");
    yield* w.assistantItem("b", "run-b1", "item-b1", 1);

    // c: failed on a usage limit.
    yield* w.thread("c", { worktreePath: "C:\\Repo\\WT-A\\" });
    yield* w.run("c", "run-c1", 1, "failed", { rootNodeId: "node-c" });
    yield* w.userItem("c", "run-c1", "item-c1", 1);
    yield* w.item("c", "run-c1", "item-c2", 2, {
      type: "error",
      nodeId: "node-c",
      status: "failed",
      failure: {
        class: "usage_limit",
        message: "Usage limit reached",
        code: "rate_limited",
        retryable: false,
        resetAt: "2026-01-01T07:00:00.000Z",
      },
    });

    // e: forked from a thread that is not stored, in another project.
    yield* w.thread("e", {
      projectId: "project:two",
      forkedFrom: { type: "run", threadId: "missing", runId: "run-missing" },
    });

    // g: deleted, the fork source of h.
    yield* w.thread("g", {});
    yield* w.run("g", "run-g1", 1, "completed");
    yield* w.userItem("g", "run-g1", "item-g1", 1);
    yield* w.assistantItem("g", "run-g1", "item-g2", 2);
    yield* w.run("g", "run-g2", 2, "completed");
    yield* w.userItem("g", "run-g2", "item-g3", 3);
    yield* w.assistantItem("g", "run-g2", "item-g4", 4);

    // h: forked from g's first run.
    yield* w.thread("h", { forkedFrom: { type: "run", threadId: "g", runId: "run-g1" } });
    yield* w.run("h", "run-h1", 1, "completed");
    yield* w.userItem("h", "run-h1", "item-h1", 1);
    yield* w.assistantItem("h", "run-h1", "item-h2", 2);
    yield* w.assistantItem("h", "run-h1", "item-h3", 3);

    // f: archived, two guest messages waiting, latest run is a background wake.
    yield* w.thread("f", {});
    yield* w.run("f", "run-f1", 1, "completed");
    yield* w.message("f", "run-f1", "message:run-f1", 1, {
      createdBy: "system",
      creationSource: "server",
      notification: {
        source: { kind: "background_task" },
        outcome: "updated",
        summary: "Build still running",
      },
    });
    yield* w.userItem("f", "run-f1", "item-f1", 1);
    yield* w.assistantItem("f", "run-f1", "item-f2", 2);

    // Final thread states, in updatedAt order.
    const guestShare = {
      id: "share-f",
      host: "guest.example.test",
      createdAt: "2026-01-01T00:00:00.000Z",
      expiresAt: "2026-01-02T00:00:00.000Z",
      guestName: "Sam",
      messages: [
        { id: "gm1", text: "one", status: "pending", submittedAt: "2026-01-01T00:01:00.000Z" },
        { id: "gm2", text: "two", status: "sent", submittedAt: "2026-01-01T00:02:00.000Z" },
        { id: "gm3", text: "three", status: "pending", submittedAt: "2026-01-01T00:03:00.000Z" },
      ],
    };
    yield* w.finalThread("g", "thread.deleted", { updatedAt: at(10), deletedAt: at(10) });
    yield* w.finalThread("a", "thread.metadata-updated", {
      worktreePath: "/repo/wt-a",
      branch: "feature/a",
      activeProviderThreadId: "pt-a-codex",
      tags: ["alpha"],
      pinnedAt: at(5),
      pinOrderKey: "a0",
      updatedAt: at(11),
    });
    yield* w.finalThread("b", "thread.metadata-updated", {
      createdBy: "agent",
      creationSource: "provider",
      lineage: { parentThreadId: "d", relationshipToParent: "subagent", rootThreadId: "d" },
      updatedAt: at(12),
    });
    yield* w.finalThread("c", "thread.metadata-updated", {
      worktreePath: "C:\\Repo\\WT-A\\",
      updatedAt: at(13),
    });
    yield* w.finalThread("d", "thread.metadata-updated", {
      activeProviderThreadId: "pt-d-claude",
      updatedAt: at(14),
    });
    yield* w.finalThread("e", "thread.metadata-updated", {
      projectId: "project:two",
      forkedFrom: { type: "run", threadId: "missing", runId: "run-missing" },
      settledOverride: "settled",
      settledAt: at(6),
      updatedAt: at(15),
    });
    yield* w.finalThread("f", "thread.archived", {
      guestShare,
      archivedAt: at(16),
      updatedAt: at(16),
    });
    yield* w.finalThread("h", "thread.metadata-updated", {
      forkedFrom: { type: "run", threadId: "g", runId: "run-g1" },
      updatedAt: at(17),
    });
    yield* insertEvents(12, 3);
  });

// World 2: fork chains, rollbacks, v1 imports, queue blocks, secret cards, PR watches.
const buildWorld2 = (w: World) =>
  Effect.gen(function* () {
    // p1: v1 import with runless items and a rolled-back run.
    yield* w.thread("p1", { historyOrigin: "v1_import", worktreePath: "/srv/p" });
    yield* w.userItem("p1", null, "item-p1-0a", 1);
    yield* w.assistantItem("p1", null, "item-p1-0b", 2);
    yield* w.run("p1", "run-p1-1", 1, "completed");
    yield* w.userItem("p1", "run-p1-1", "item-p1-1", 3);
    yield* w.assistantItem("p1", "run-p1-1", "item-p1-2", 4);
    yield* w.run("p1", "run-p1-2", 2, "rolled_back");
    yield* w.userItem("p1", "run-p1-2", "item-p1-3", 5);
    yield* w.run("p1", "run-p1-3", 3, "completed");
    yield* w.userItem("p1", "run-p1-3", "item-p1-4", 6);

    // p2: fork of p1 through run 3 (the rolled-back run 2 was rolled back before the fork).
    yield* w.thread("p2", {
      forkedFrom: { type: "run", threadId: "p1", runId: "run-p1-3" },
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "p1" },
    });
    yield* w.run("p2", "run-p2-1", 1, "completed");
    yield* w.userItem("p2", "run-p2-1", "item-p2-1", 1);

    // p3: fork of the fork; inherits p2's prefix.
    yield* w.thread("p3", {
      forkedFrom: { type: "run", threadId: "p2", runId: "run-p2-1" },
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "p1" },
    });
    yield* w.run("p3", "run-p3-1", 1, "queued");
    yield* w.userItem("p3", "run-p3-1", "item-p3-1", 1, { inputIntent: "queued_turn" });

    // p4: a side chat fork does not inherit.
    yield* w.thread("p4", {
      forkedFrom: { type: "run", threadId: "p1", runId: "run-p1-1" },
      lineage: {
        parentThreadId: "p1",
        relationshipToParent: null,
        rootThreadId: "p1",
        sideChat: true,
      },
    });

    yield* w.run("p4", "run-p4-1", 1, "running");
    yield* w.item("p4", "run-p4-1", "edit-1", 1, {
      type: "file_change",
      status: "running",
      completedAt: null,
      fileName: "src/main.rs",
    });

    // p5: a usage-limit failure that holds a queued run.
    yield* w.thread("p5", { projectId: "project:two" });
    yield* w.run("p5", "run-p5-1", 1, "failed", { rootNodeId: "node-p5" });
    yield* w.item("p5", "run-p5-1", "item-p5-err", 1, {
      type: "error",
      nodeId: "node-p5",
      status: "failed",
      failure: {
        class: "usage_limit",
        message: "Limit hit",
        code: null,
        retryable: true,
        resetAt: "2026-01-01T09:30:00.000Z",
      },
    });
    yield* w.run("p5", "run-p5-2", 2, "queued");

    // p6: an active run waiting on a secret card, and a pending approval.
    yield* w.thread("p6", { projectId: "project:two" });
    yield* w.run("p6", "run-p6-1", 1, "running");
    yield* w.message("p6", "run-p6-1", "message:run-p6-1", 1);
    yield* w.item("p6", "run-p6-1", "secret-1", 2, {
      type: "secret_request",
      nodeId: "node-p6",
      status: "waiting",
      completedAt: null,
      label: "API key",
      reason: "Needed for deploy",
      secretStatus: "pending",
    });
    yield* w.runtimeRequest("p6", "req-p6-input", "user_input", 1);
    yield* w.item("p6", "run-p6-1", "wait-1", 3, {
      type: "dynamic_tool",
      status: "running",
      completedAt: null,
      toolName: "mcp__t3-code__t3_thread_wait",
      input: { threadIds: ["k1"] },
    });

    // k1: pending command approval newer than nothing else; failed with a non-limit error.
    yield* w.thread("k1", { projectId: "project:two", worktreePath: "/srv/p/" });
    yield* w.run("k1", "run-k1-1", 1, "failed", { rootNodeId: "node-k1" });
    yield* w.item("k1", "run-k1-1", "item-k1-err", 1, {
      type: "error",
      nodeId: "node-k1",
      status: "failed",
      failure: { class: "provider_error", message: "Boom", code: "E1", retryable: null },
    });
    yield* w.runtimeRequest("k1", "req-k1-cmd", "command", 2);

    // k2: interrupted run with a stop request and persistent background tool.
    yield* w.thread("k2", {});
    yield* w.run("k2", "run-k2-1", 1, "interrupted");
    yield* w.item("k2", "run-k2-1", "stop-k2", 1, {
      type: "run_interrupt_request",
      message: "Stop",
    });
    yield* w.item("k2", "run-k2-1", "tool-k2", 2, {
      type: "dynamic_tool",
      status: "running",
      completedAt: null,
      toolName: "background",
      input: { persistent: true },
    });
    yield* w.item("k2", "run-k2-1", "mon-k2", 3, {
      type: "command_execution",
      status: "running",
      completedAt: null,
      input: "  tail -f log  ",
      monitor: true,
    });

    // k3: provider thread rows without an app thread id fall back to the payload.
    yield* w.thread("k3", { worktreePath: "/SRV/P" });
    yield* w.providerThread("k3", "pt-k3", "codex", 1, {
      ownerNodeId: "node-owned",
    });
    yield* w.providerThread("k3", "pt-k3-main", "cursor", 2);

    // k4: a pull request watch and a link card answered by a later user message.
    yield* w.thread("k4", {});
    yield* w.run("k4", "run-k4-1", 1, "completed");
    yield* w.item("k4", "run-k4-1", "link-k4", 1, {
      type: "link_request",
      nodeId: "node-k4",
      status: "waiting",
      completedAt: null,
      reason: "Link it",
      linkStatus: "pending",
    });
    yield* w.message("k4", null, "message:k4-later", 5);

    const prLink = {
      host: "github.com",
      repository: "Acme/Widgets",
      number: 42,
      url: "https://github.com/Acme/Widgets/pull/42",
      source: "agent",
      linkedAt: "2026-01-01T00:01:00.000Z",
      snapshot: null,
      stack: null,
      watch: {
        startedAt: "2026-01-01T00:02:00.000Z",
        headSha: null,
        failedChecks: [],
        passed: false,
        passedChecks: [],
        remarksThrough: "2026-01-01T00:02:00.000Z",
        remarkIds: [],
        conflicting: false,
        wakes: 0,
        checksPending: true,
      },
    };

    yield* w.finalThread("p1", "thread.metadata-updated", {
      historyOrigin: "v1_import",
      worktreePath: "/srv/p",
      updatedAt: at(20),
    });
    yield* w.finalThread("p2", "thread.metadata-updated", {
      forkedFrom: { type: "run", threadId: "p1", runId: "run-p1-3" },
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "p1" },
      createdAt: at(8),
      updatedAt: at(21),
    });
    yield* w.finalThread("p3", "thread.metadata-updated", {
      forkedFrom: { type: "run", threadId: "p2", runId: "run-p2-1" },
      lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: "p1" },
      createdAt: at(9),
      updatedAt: at(22),
    });
    yield* w.finalThread("p4", "thread.metadata-updated", {
      forkedFrom: { type: "run", threadId: "p1", runId: "run-p1-1" },
      lineage: {
        parentThreadId: "p1",
        relationshipToParent: null,
        rootThreadId: "p1",
        sideChat: true,
      },
      updatedAt: at(23),
    });
    yield* w.finalThread("p5", "thread.metadata-updated", {
      projectId: "project:two",
      limitRecovery: null,
      updatedAt: at(24),
    });
    yield* w.finalThread("p6", "thread.metadata-updated", {
      projectId: "project:two",
      snoozedUntil: at(90),
      snoozedAt: at(3),
      updatedAt: at(25),
    });
    yield* w.finalThread("k1", "thread.metadata-updated", {
      projectId: "project:two",
      worktreePath: "/srv/p/",
      updatedAt: at(26),
    });
    yield* w.finalThread("k2", "thread.archived", {
      archivedAt: at(27),
      updatedAt: at(27),
    });
    yield* w.finalThread("k3", "thread.metadata-updated", {
      activeProviderThreadId: "pt-k3-main",
      worktreePath: "/SRV/P",
      updatedAt: at(28),
    });
    yield* w.finalThread("k4", "thread.metadata-updated", {
      pullRequests: [prLink],
      updatedAt: at(29),
    });
    yield* insertEvents(7, 0);
  });

// World 3: older settled threads for getOlderSettledThreads.
const buildWorld3 = (w: World) =>
  Effect.gen(function* () {
    const settled = (minutes: number) => ({ settledOverride: "settled", settledAt: at(minutes) });
    yield* w.thread("s1", settled(30));
    yield* w.run("s1", "run-s1-1", 1, "completed");
    yield* w.userItem("s1", "run-s1-1", "item-s1-1", 1);
    yield* w.thread("s2", settled(31));
    yield* w.thread("s3", { projectId: "project:two", ...settled(31) });
    yield* w.thread("s4", {
      ...settled(32),
      lineage: { parentThreadId: "s1", relationshipToParent: "subagent", rootThreadId: "s1" },
    });
    yield* w.thread("s5", { ...settled(33), archivedAt: at(34) });
    yield* w.thread("s6", {});
    yield* w.thread("s7", { ...settled(29), tags: ["agents-team-session"] });
    yield* insertEvents(4, 2);
  });

const quote = (value: unknown): string => {
  if (value === null || value === undefined) return "NULL";
  if (typeof value === "number" || typeof value === "bigint") return String(value);
  if (value instanceof Uint8Array) return `X'${Buffer.from(value).toString("hex")}'`;
  return `'${String(value).replaceAll("'", "''")}'`;
};

const dumpDatabase = Effect.gen(function* () {
  const sql = yield* SqlClient.SqlClient;
  const objects = yield* sql<{ type: string; name: string; tbl_name: string; sql: string }>`
    SELECT type, name, tbl_name, sql FROM sqlite_master
    WHERE sql IS NOT NULL AND type IN ('table', 'index')
      AND (tbl_name LIKE 'orchestration_v2_projection_%' OR tbl_name IN ('orchestration_events', 'projection_projects'))
    ORDER BY CASE type WHEN 'table' THEN 0 ELSE 1 END, rowid`;
  const tables = objects.filter(
    (object) => object.type === "table" && !/CREATE VIRTUAL TABLE/i.test(object.sql),
  );
  const virtualNames = objects
    .filter((object) => /CREATE VIRTUAL TABLE/i.test(object.sql))
    .map((object) => object.name);
  const shadow = (name: string) => virtualNames.some((v) => name.startsWith(`${v}_`));
  const ddl = objects
    .filter((object) => !/CREATE VIRTUAL TABLE/i.test(object.sql) && !shadow(object.tbl_name))
    .map((object) => `${object.sql};`)
    .join("\n");
  const inserts: Array<string> = [];
  for (const table of tables) {
    if (shadow(table.name)) continue;
    const rows = yield* sql.unsafe<Record<string, unknown>>(`SELECT * FROM "${table.name}"`);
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

type RpcCases = {
  readonly family: ReadonlyArray<string>;
  readonly older: ReadonlyArray<readonly [string, Any]>;
};

const recordRpcs = (name: string, rpc: RpcCases) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const store = yield* ProjectionStore.ProjectionStoreV2;
    const events = yield* OrchestrationEventStore.OrchestrationEventStore;
    const answers: Record<string, unknown> = {};
    // getOrchestrationV2ArchivedShellSnapshot; these worlds hold no projects, so the
    // enrichment of their shells has nothing to add.
    const archived = yield* loadShellSnapshotParts({
      sql,
      readThreads: store.readShellSnapshot({ location: "archive" }),
      listProjects: Effect.succeed([]),
      latestSequence: events.latestApplicationSequence,
    });
    answers["archived"] = encodeArchived({
      schemaVersion: archived.threads.schemaVersion,
      snapshotSequence: archived.snapshotSequence,
      projects: archived.projects,
      threads: archived.threads.archivedThreads,
    });
    for (const threadId of rpc.family) {
      // readOmittableShellRows({ familyOf })
      const family = yield* loadShellSnapshotParts({
        sql,
        readThreads: store.readShellSnapshot({ location: "active", familyOf: threadId as never }),
        listProjects: Effect.succeed([]),
        latestSequence: events.latestApplicationSequence,
      });
      answers[`family:${threadId}`] = encodeFamily({
        snapshotSequence: family.snapshotSequence,
        threads: family.threads.threads,
      });
    }
    for (const [caseName, input] of rpc.older) {
      const page = yield* loadOlderSettledThreadsPage({
        sql,
        listThreads: store.listOlderSettledThreads(input as never),
        readThreads: (threadIds) => store.readShellSnapshot({ location: "active", threadIds }),
        latestSequence: events.latestApplicationSequence,
      });
      answers[`older:${caseName}`] = { input, output: encodeOlderPage(page) };
    }
    fs.writeFileSync(path.join(outDir, `${name}_rpcs.json`), `${JSON.stringify(answers)}\n`);
  });

const record = (
  name: string,
  build: (w: World) => Effect.Effect<void, unknown, SqlClient.SqlClient>,
  cases: ReadonlyArray<readonly [string, ProjectionStore.ShellSnapshotOptions | undefined]>,
  ids: ReadonlyArray<string>,
  rpc: RpcCases,
) =>
  Effect.gen(function* () {
    const store = yield* ProjectionStore.ProjectionStoreV2;
    yield* build(world(store));
    const { ddl, data } = yield* dumpDatabase;
    fs.writeFileSync(path.join(outDir, "schema.sql"), `${ddl}\n`);
    fs.writeFileSync(path.join(outDir, `${name}.sql`), `${data}\n`);
    for (const [caseName, options] of cases) {
      const snapshot = yield* store.getShellSnapshot(options);
      fs.writeFileSync(
        path.join(outDir, `${name}_${caseName}.json`),
        `${JSON.stringify(encodeSnapshot(snapshot))}\n`,
      );
    }
    const shells: Record<string, unknown> = {};
    for (const id of ids) {
      const shell = yield* store.getThreadShell(id as never);
      shells[id] = shell === null ? null : encodeShell(shell);
    }
    fs.writeFileSync(
      path.join(outDir, `${name}_thread_shells.json`),
      `${JSON.stringify(shells)}\n`,
    );
    yield* recordRpcs(name, rpc);
  }).pipe(
    Effect.provide(
      Layer.mergeAll(ProjectionStore.layer, OrchestrationEventStore.layer).pipe(
        Layer.provideMerge(SqlitePersistence.layerMemory),
      ),
    ),
  );

const program = Effect.gen(function* () {
  yield* record(
    "world",
    buildWorld1,
    [
      ["default", undefined],
      ["active", { location: "active" }],
      ["archive", { location: "archive" }],
      ["project", { projectId: "project:two" as never }],
      ["family", { familyOf: "b" as never }],
      ["worktree", { worktreePath: "c:/repo/wt-a" }],
      ["thread_ids", { threadIds: ["h", "a", "g", "zz"] as never }],
    ],
    ["a", "b", "c", "d", "e", "f", "g", "h", "zz"],
    { family: ["b", "a", "g", "zz"], older: [] },
  );
  yield* record(
    "world2",
    buildWorld2,
    [
      ["default", undefined],
      ["active", { location: "active" }],
      ["archive", { location: "archive" }],
      ["project", { projectId: "project:two" as never }],
      ["family", { familyOf: "p3" as never }],
      ["worktree", { worktreePath: "/srv/p" }],
      ["thread_ids", { threadIds: ["p3", "k4"] as never }],
    ],
    ["p1", "p2", "p3", "p4", "p5", "p6", "k1", "k2", "k3", "k4", "zz"],
    { family: ["p3", "k2"], older: [] },
  );
  const before = { settledAt: "2026-01-02T00:00:00.000Z" };
  yield* record("world3", buildWorld3, [["default", undefined]], ["s1", "s4"], {
    family: ["s4"],
    older: [
      ["page", { before, limit: 10 }],
      ["counts", { before, limit: 0 }],
      ["cursor", { before: { settledAt: iso(31), threadId: "s2" }, limit: 10 }],
      ["strict", { before: { settledAt: iso(31) }, limit: 1 }],
      ["projects", { before, projectIds: ["project:two"], limit: 5 }],
      ["projects_counts", { before, projectIds: ["project:one", "project:two"], limit: 0 }],
      ["no_projects", { before, projectIds: [], limit: 5 }],
      ["empty", { before: { settledAt: "2025-01-01T00:00:00.000Z" }, limit: 5 }],
    ],
  });
});

Effect.runPromise(program as never).then(
  () => console.log("done", outDir),
  (error) => {
    console.error(error);
    process.exit(1);
  },
);
