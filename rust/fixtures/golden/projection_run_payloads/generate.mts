// Regenerates rust/fixtures/golden/projection_run_payloads from the real contracts.
// From a checkout with dependencies installed (`pnpm install` done), run:
//   node rust/fixtures/golden/projection_run_payloads/generate.mts
// and format the output with `vp fmt rust/fixtures/golden/projection_run_payloads`.
// Set ORTRES_ROOT to read the contracts of another checkout of the same commit, and pass an
// output directory as the first argument to write somewhere else.
// Each case is a stored `payload_json` for one schema; the expected output is what
// `Schema.decodeUnknownExit(Schema.fromJsonString(<schema>))` then
// `Schema.encodeSync(Schema.toCodecJson(<type schema>))` produce, as compact `JSON.stringify`
// text, or `null` when the decode fails. The second encode is checked to equal the encode with
// the stored schema itself.
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = process.env.ORTRES_ROOT ?? path.resolve(here, "../../../..");
const fromRoot = (p: string) => pathToFileURL(path.join(root, p)).href;
const contracts = await import(fromRoot("packages/contracts/src/index.ts"));
const Schema = await import(fromRoot("packages/contracts/node_modules/effect/dist/Schema.js"));
const Exit = await import(fromRoot("packages/contracts/node_modules/effect/dist/Exit.js"));

// The schemas `ProjectionStore` decodes these rows with, and the type each one encodes.
const schemas = {
  run: [contracts.OrchestrationV2RunJson, contracts.OrchestrationV2Run],
  run_attempt: [contracts.OrchestrationV2RunAttemptJson, contracts.OrchestrationV2RunAttempt],
  node: [contracts.OrchestrationV2ExecutionNodeJson, contracts.OrchestrationV2ExecutionNode],
  subagent: [contracts.OrchestrationV2SubagentJson, contracts.OrchestrationV2Subagent],
  message: [
    contracts.OrchestrationV2ConversationMessageJson,
    contracts.OrchestrationV2ConversationMessage,
  ],
  plan: [contracts.OrchestrationV2PlanArtifact, contracts.OrchestrationV2PlanArtifact],
} as const;
type SchemaName = keyof typeof schemas;

type Any = Record<string, any>;
const cases: Array<{ schema: SchemaName; name: string; payload: string }> = [];
const add = (schema: SchemaName, name: string, payload: unknown) =>
  cases.push({
    schema,
    name: `${schema}_${name}`,
    payload: typeof payload === "string" ? payload : JSON.stringify(payload),
  });
const without = (value: Any, ...keys: string[]) =>
  Object.fromEntries(Object.entries(value).filter(([key]) => !keys.includes(key)));
const reversed = (value: Any) => Object.fromEntries(Object.entries(value).reverse());

// Every schema gets the same shape cases; members add their own below.
const shapeCases = (
  schema: SchemaName,
  min: Any,
  full: Any,
  dates: Any,
  rejections: Record<string, Any | string>,
) => {
  add(schema, "min", min);
  add(schema, "full", full);
  add(schema, "extra_keys", { extra: 1, ...min, more: { a: 1 } });
  add(schema, "keys_out_of_order", reversed(full));
  add(schema, "dates_non_canonical", { ...full, ...dates });
  add(schema, "not_object", "[1,2]");
  add(schema, "json_null", "null");
  add(schema, "not_json", "{nope");
  for (const [name, payload] of Object.entries(rejections)) add(schema, name, payload);
};

const model = { instanceId: "codex", model: "gpt-5" };
const providerRef = { driver: "codex", nativeId: "n1", strength: "strong" };
const providerRefFull = {
  driver: " codex ",
  nativeId: " n1 ",
  strength: "weak",
  fingerprint: " fp ",
  ordinal: 4,
};

// ---------------------------------------------------------------------------------------------
// Run

const runMin: Any = {
  id: "run:1",
  threadId: "thread:1",
  ordinal: 1,
  providerInstanceId: "codex",
  modelSelection: model,
  providerThreadId: null,
  userMessageId: "msg:1",
  rootNodeId: null,
  activeAttemptId: null,
  status: "queued",
  requestedAt: "2026-01-01T00:00:00.000Z",
  startedAt: null,
  completedAt: null,
  checkpointId: null,
  contextHandoffId: null,
};
const runFull: Any = {
  id: " run:1 ",
  threadId: "thread:1",
  ordinal: 2,
  providerInstanceId: " codex ",
  modelSelection: {
    provider: "claude",
    model: " opus ",
    options: [{ id: "effort", value: "high" }],
  },
  providerThreadId: " pt:1 ",
  userMessageId: "msg:1",
  rootNodeId: "node:1",
  activeAttemptId: "attempt:1",
  status: "running",
  waitingForCapacity: true,
  queuePosition: 3,
  queueHeld: false,
  steerWhenReadyRunId: "run:0",
  requestedAt: "2026-01-01T00:00:00.000Z",
  startedAt: "2026-01-01T00:00:01.000Z",
  completedAt: "2026-01-01T00:00:02.000Z",
  checkpointId: "cp:1",
  contextHandoffId: "h:1",
  restartContinuationOfRunId: " run:a ",
  manualContinuationOfRunId: "run:b",
  usageLimitContinuationOfRunId: "run:c",
  delegatedTaskId: "node:9",
  workStartedAt: "2026-01-01T00:00:01.500Z",
  restartCancelledBackgroundWork: [
    { kind: "shell", label: " npm test ", id: " sh1 ", awaited: true },
    { kind: "subagent", label: "x" },
  ],
  sourcePlanRef: { threadId: " thread:2 ", planId: "plan:1", extra: 1 },
  delegatedCompletion: {
    disposition: "open",
    nextGeneration: 2,
    delivery: { generation: 1, messageId: " msg:2 ", taskIds: [" node:3 ", "node:4"] },
  },
  workspacePreparation: {
    type: "worktree",
    baseRef: " main\u00a0",
    branch: "\tfeature ",
    startFromOrigin: true,
    repositories: [{ path: " a " }, { path: "b" }],
  },
  freshContext: true,
  outputSchema: { type: "object", "2": [1.5, null], properties: { b: {}, a: true } },
  output: { value: { z: [1, "s", null], a: { "10": 1, "1": 2 } }, submittedAt: "whenever" },
};
shapeCases(
  "run",
  runMin,
  runFull,
  {
    requestedAt: "2026-01-01T00:00:00Z",
    startedAt: "2026-01-01T05:00:00+05:00",
    completedAt: "2026-01-01T00:00:02.5Z",
    workStartedAt: "2026-01-01T00:00:01.123456Z",
  },
  {
    bad_status: { ...runMin, status: "paused" },
    ordinal_zero: { ...runMin, ordinal: 0 },
    requested_missing: without(runMin, "requestedAt"),
    requested_invalid: { ...runMin, requestedAt: "yesterday" },
    work_started_null: { ...runMin, workStartedAt: null },
    bad_model: { ...runMin, modelSelection: { instanceId: "codex" } },
    waiting_false: { ...runMin, waitingForCapacity: false },
    blank_id: { ...runMin, id: " " },
    bad_provider_instance: { ...runMin, providerInstanceId: "9x" },
  },
);
add("run", "queue_position_null", { ...runMin, queuePosition: null });
add("run", "queue_position_zero", { ...runMin, queuePosition: 0 });
add("run", "status_rolled_back", { ...runMin, status: "rolled_back" });
add("run", "workspace_root", {
  ...runMin,
  workspacePreparation: { type: "root", extra: 1 },
});
add("run", "workspace_root_branch", {
  ...runMin,
  workspacePreparation: { branch: " b ", type: "root" },
});
add("run", "workspace_existing", {
  ...runMin,
  workspacePreparation: { type: "existing_worktree", worktreePath: " /w ", branch: "x" },
});
add("run", "workspace_existing_blank_path", {
  ...runMin,
  workspacePreparation: { type: "existing_worktree", worktreePath: " " },
});
add("run", "workspace_bad_type", { ...runMin, workspacePreparation: { type: "other" } });
add("run", "workspace_blank_branch", {
  ...runMin,
  workspacePreparation: { type: "root", branch: " \t" },
});
add("run", "workspace_unicode_space_branch", {
  ...runMin,
  workspacePreparation: { type: "root", branch: "\u3000" },
});
add("run", "workspace_worktree_no_base", {
  ...runMin,
  workspacePreparation: { type: "worktree" },
});
add("run", "workspace_too_many_repositories", {
  ...runMin,
  workspacePreparation: {
    type: "worktree",
    baseRef: "main",
    repositories: Array.from({ length: 129 }, (_, i) => ({ path: `p${i}` })),
  },
});
add("run", "workspace_max_repositories", {
  ...runMin,
  workspacePreparation: {
    type: "worktree",
    baseRef: "main",
    repositories: Array.from({ length: 128 }, (_, i) => ({ path: `p${i}` })),
  },
});
add("run", "restart_work_bad_kind", {
  ...runMin,
  restartCancelledBackgroundWork: [{ kind: "job", label: "x" }],
});
add("run", "restart_work_awaited_false", {
  ...runMin,
  restartCancelledBackgroundWork: [{ kind: "task", label: "x", awaited: false }],
});
add("run", "delegated_completion_null_delivery", {
  ...runMin,
  delegatedCompletion: { disposition: "stopped", nextGeneration: 1, delivery: null },
});
add("run", "delegated_completion_bad_disposition", {
  ...runMin,
  delegatedCompletion: { disposition: "closed", nextGeneration: 1, delivery: null },
});
add("run", "source_plan_ref_missing_plan", {
  ...runMin,
  sourcePlanRef: { threadId: "t" },
});
add("run", "output_schema_array", { ...runMin, outputSchema: [1] });
add("run", "output_schema_null", { ...runMin, outputSchema: null });
add("run", "output_null_value", {
  ...runMin,
  output: { value: null, submittedAt: "" },
});
add("run", "output_missing_value", { ...runMin, output: { submittedAt: "x" } });
add("run", "output_bad_submitted", { ...runMin, output: { value: 1, submittedAt: 5 } });
const rawRun = JSON.stringify(runMin).slice(0, -1);
add(
  "run",
  "output_raw_numbers",
  `${rawRun},"output":{"value":[1.0,-0,1e2,0.5],"submittedAt":"x"}}`,
);
add("run", "output_raw_huge", `${rawRun},"output":{"value":1e21,"submittedAt":"x"}}`);
add("run", "output_schema_raw_key_order", `${rawRun},"outputSchema":{"b":1,"10":2,"a":3,"1":4}}`);

// ---------------------------------------------------------------------------------------------
// Run attempt

const attemptMin: Any = {
  id: "attempt:1",
  runId: "run:1",
  attemptOrdinal: 1,
  rootNodeId: "node:1",
  providerInstanceId: "codex",
  providerThreadId: "pt:1",
  providerTurnId: null,
  reason: "initial",
  status: "pending",
  startedAt: null,
  completedAt: null,
};
const attemptFull: Any = {
  id: " attempt:1 ",
  nativeThreadId: " native ",
  runId: "run:1",
  attemptOrdinal: 3,
  rootNodeId: "node:1",
  providerInstanceId: "claude_2",
  providerThreadId: " pt:1 ",
  providerTurnId: " pturn:1 ",
  reason: "provider_recovery",
  status: "superseded",
  startedAt: "2026-01-01T00:00:00.000Z",
  completedAt: "2026-01-01T00:00:01.000Z",
  startedModes: { interactionMode: "plan", runtimeMode: "auto-accept-edits", extra: 1 },
};
shapeCases(
  "run_attempt",
  attemptMin,
  attemptFull,
  { startedAt: "2026-01-01T00:00:00Z", completedAt: "2025-12-31T19:00:01-05:00" },
  {
    bad_reason: { ...attemptMin, reason: "restart" },
    bad_status: { ...attemptMin, status: "waiting" },
    root_node_null: { ...attemptMin, rootNodeId: null },
    ordinal_fraction: { ...attemptMin, attemptOrdinal: 1.5 },
    bad_modes: {
      ...attemptMin,
      startedModes: { runtimeMode: "read-only", interactionMode: "plan" },
    },
    native_thread_number: { ...attemptMin, nativeThreadId: 5 },
    started_invalid: { ...attemptMin, startedAt: "x" },
  },
);
add("run_attempt", "native_thread_empty", { ...attemptMin, nativeThreadId: "" });
add("run_attempt", "ordinal_integral_float", { ...attemptMin, attemptOrdinal: 2.0 });

// ---------------------------------------------------------------------------------------------
// Execution node

const nodeMin: Any = {
  id: "node:1",
  threadId: "thread:1",
  runId: null,
  parentNodeId: null,
  rootNodeId: "node:1",
  kind: "root_turn",
  status: "idle",
  countsForRun: false,
  providerThreadId: null,
  providerTurnId: null,
  nativeItemRef: null,
  runtimeRequestId: null,
  checkpointScopeId: null,
  startedAt: null,
  completedAt: null,
};
const nodeFull: Any = {
  id: " node:2 ",
  threadId: "thread:1",
  runId: " run:1 ",
  parentNodeId: "node:1",
  rootNodeId: "node:1",
  kind: "tool_call",
  status: "rolled_back",
  countsForRun: true,
  providerThreadId: "pt:1",
  providerTurnId: "pturn:1",
  nativeItemRef: providerRefFull,
  runtimeRequestId: " req:1 ",
  checkpointScopeId: "scope:1",
  startedAt: "2026-01-01T00:00:00.000Z",
  completedAt: "2026-01-01T00:00:01.000Z",
};
shapeCases(
  "node",
  nodeMin,
  nodeFull,
  { startedAt: "2026-01-01T00:00:00.1Z", completedAt: "2026-01-01T01:00:01+01:00" },
  {
    bad_kind: { ...nodeMin, kind: "tool" },
    bad_status: { ...nodeMin, status: "superseded" },
    counts_missing: without(nodeMin, "countsForRun"),
    counts_string: { ...nodeMin, countsForRun: "true" },
    bad_native_ref: { ...nodeMin, nativeItemRef: { driver: "codex", strength: "strong" } },
    root_null: { ...nodeMin, rootNodeId: null },
  },
);
add("node", "native_ref_min", { ...nodeMin, nativeItemRef: providerRef });

// ---------------------------------------------------------------------------------------------
// Subagent

const subagentMin: Any = {
  id: "node:7",
  threadId: "thread:1",
  runId: null,
  parentNodeId: "node:1",
  origin: "provider_native",
  createdBy: "agent",
  driver: "codex",
  providerInstanceId: "codex",
  providerThreadId: null,
  childThreadId: null,
  nativeTaskRef: null,
  prompt: "",
  title: null,
  model: null,
  status: "running",
  result: null,
  startedAt: null,
  completedAt: null,
  updatedAt: "2026-01-01T00:00:00.000Z",
};
const subagentFull: Any = {
  id: "node:7",
  threadId: " thread:1 ",
  runId: "run:1",
  parentNodeId: "node:1",
  origin: "app_owned",
  createdBy: "user",
  driver: " claude ",
  providerInstanceId: "claude",
  providerThreadId: "pt:7",
  childThreadId: " thread:7 ",
  remoteChild: {
    environmentId: " env:1 ",
    threadId: "thread:r",
    label: " remote ",
    title: "T",
    runId: "run:r",
    stoppedThere: false,
    stopCount: 2,
  },
  nativeTaskRef: providerRef,
  prompt: " do it ",
  title: " Title ",
  model: "opus",
  modelSelection: model,
  executedModel: " gpt-5-mini ",
  completionWake: "settled_only",
  completionDelivery: { state: "claimed", observedByRunId: " run:2 " },
  cancelledRunId: "run:3",
  status: "completed",
  progress: "half",
  workflow: {
    name: " wf ",
    runHandles: { runId: " r1 ", transcriptDir: "/t", scriptPath: "/s.js", extra: 1 },
    phases: [{ index: 0, title: " Plan " }],
    agents: [
      {
        index: 0,
        label: " a ",
        agentId: "ag1",
        childThreadId: " thread:c ",
        state: "completed",
        phaseIndex: 0,
        phaseTitle: "Plan",
        model: "m",
        effort: "high",
        speed: "fast",
        attempt: 1,
        totalTokens: 10,
        toolCalls: 2,
        durationMs: 3,
        queuedAt: 1700000000000,
        startedAt: 1700000000001,
        completedAt: 1700000000002,
        prompt: " p ",
        result: " r ",
      },
      { index: 1, label: "b", state: "queued" },
    ],
    totalTokens: 10,
    toolCalls: 2,
    durationMs: 3,
  },
  result: " done ",
  startedAt: "2026-01-01T00:00:00.000Z",
  completedAt: "2026-01-01T00:00:01.000Z",
  updatedAt: "2026-01-01T00:00:01.000Z",
  promptOmitted: true,
  resultOmitted: true,
};
shapeCases(
  "subagent",
  subagentMin,
  subagentFull,
  {
    startedAt: "2026-01-01T00:00:00Z",
    completedAt: "2026-01-01T00:00:01.9999Z",
    updatedAt: "2026-01-01T02:00:01+02:00",
  },
  {
    bad_origin: { ...subagentMin, origin: "remote" },
    bad_actor: { ...subagentMin, createdBy: "bot" },
    updated_null: { ...subagentMin, updatedAt: null },
    result_missing: without(subagentMin, "result"),
    prompt_omitted_false: { ...subagentMin, promptOmitted: false },
    bad_wake: { ...subagentMin, completionWake: "never" },
    bad_delivery_state: {
      ...subagentMin,
      completionDelivery: { state: "lost", observedByRunId: null },
    },
    workflow_empty_prompt: {
      ...subagentMin,
      workflow: { phases: [], agents: [{ index: 0, label: "a", state: "failed", prompt: "" }] },
    },
    workflow_missing_agents: { ...subagentMin, workflow: { phases: [] } },
    workflow_bad_agent_state: {
      ...subagentMin,
      workflow: { phases: [], agents: [{ index: 0, label: "a", state: "done" }] },
    },
    workflow_negative_index: {
      ...subagentMin,
      workflow: { phases: [{ index: -1, title: "x" }], agents: [] },
    },
    bad_remote_child: { ...subagentMin, remoteChild: { environmentId: "e", threadId: "t" } },
  },
);
add("subagent", "workflow_min", { ...subagentMin, workflow: { phases: [], agents: [] } });
add("subagent", "workflow_prompt_spaces", {
  ...subagentMin,
  workflow: { phases: [], agents: [{ index: 0, label: "a", state: "running", prompt: "  " }] },
});
add("subagent", "delivery_null_observer", {
  ...subagentMin,
  completionDelivery: { state: "pending", observedByRunId: null },
});

// ---------------------------------------------------------------------------------------------
// Conversation message

const image = {
  type: "image",
  id: "img_1",
  name: " shot.png ",
  mimeType: "image/png",
  sizeBytes: 10,
};
const file = {
  type: "file",
  id: "file-1",
  name: "notes.txt",
  mimeType: "text/plain",
  sizeBytes: 5,
  source: { _tag: "pasted-text" },
};
const messageMin: Any = {
  createdBy: "user",
  creationSource: "web",
  id: "msg:1",
  threadId: "thread:1",
  runId: null,
  nodeId: null,
  role: "user",
  text: "hello",
  attachments: [],
  streaming: false,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
};
const messageFull: Any = {
  notification: {
    source: { kind: "delegated_task", taskIds: [" node:1 "], childThreadId: "thread:2" },
    outcome: "completed",
    summary: " Done ",
    detail: "d",
  },
  createdBy: "agent",
  creationSource: "mcp",
  scheduledTaskId: " task:1 ",
  followsThreadSelection: true,
  senderThreadId: "thread:9",
  linkedSender: { environmentId: "env:1", threadId: " thread:8 ", title: " T " },
  idleCompaction: "beforeCacheExpires",
  workflowScript: false,
  id: " msg:1 ",
  threadId: "thread:1",
  runId: "run:1",
  nodeId: "node:1",
  role: "assistant",
  text: " hi ",
  attachments: [
    image,
    file,
    { type: "audio", id: "a1", name: "a.mp3", mimeType: "audio/mpeg", sizeBytes: 0 },
  ],
  streaming: true,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:01.000Z",
  delegatedCompletion: { parentRunId: " run:0 ", generation: 2, taskIds: ["node:3"] },
};
shapeCases(
  "message",
  messageMin,
  messageFull,
  { createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T09:00:01+09:00" },
  {
    bad_role: { ...messageMin, role: "tool" },
    bad_source: { ...messageMin, creationSource: "cli" },
    attachments_missing: without(messageMin, "attachments"),
    streaming_missing: without(messageMin, "streaming"),
    created_invalid: { ...messageMin, createdAt: "now" },
    follows_false: { ...messageMin, followsThreadSelection: false },
    bad_attachment: { ...messageMin, attachments: [{ ...file, sizeBytes: 0 }] },
    bad_notification: {
      ...messageMin,
      notification: { source: { kind: "system" }, outcome: "meh", summary: "s" },
    },
    bad_delegated_completion: {
      ...messageMin,
      delegatedCompletion: { parentRunId: "r", generation: 0, taskIds: [] },
    },
  },
);
add("message", "context", { ...messageMin, context: { version: 1, records: [] } });
add("message", "notification_legacy_command", {
  ...messageMin,
  notification: { source: { kind: "command" }, outcome: "unknown", summary: "s" },
});
add("message", "notification_subagent", {
  ...messageMin,
  notification: {
    source: { kind: "subagent", childThreadId: " t:1 " },
    outcome: "updated",
    summary: "s",
  },
});
add("message", "notification_unknown_kind", {
  ...messageMin,
  notification: { source: { kind: "future", x: 1 }, outcome: "failed", summary: "s" },
});
add("message", "image_source", {
  ...messageMin,
  attachments: [{ ...image, source: { x: 1 } }],
});

// ---------------------------------------------------------------------------------------------
// Plan artifact

const planMin: Any = {
  id: "plan:1",
  threadId: "thread:1",
  runId: null,
  nodeId: "node:1",
  status: "draft",
  kind: "proposed_plan",
  markdown: "",
};
const planFull: Any = {
  id: " plan:1 ",
  threadId: "thread:1",
  runId: " run:1 ",
  nodeId: "node:1",
  status: "superseded",
  detailInTurnItem: true,
  kind: "todo_list",
  steps: [
    { id: " s1 ", text: " Step ", status: "running", durationAnchorAt: "x", durationMs: 5 },
    { id: "s2", text: "Two", status: "pending", extra: 1 },
  ],
  explanation: "why",
};
shapeCases(
  "plan",
  planMin,
  planFull,
  {},
  {
    bad_kind: { ...planMin, kind: "checklist" },
    bad_status: { ...planMin, status: "open" },
    markdown_missing: without(planMin, "markdown"),
    steps_missing: { ...without(planMin, "markdown"), kind: "todo_list" },
    bad_step: { ...planFull, steps: [{ id: "s", text: " ", status: "pending" }] },
    node_null: { ...planMin, nodeId: null },
    detail_false: { ...planMin, detailInTurnItem: false },
  },
);
add("plan", "todo_min", { ...without(planMin, "markdown"), kind: "todo_list", steps: [] });
add("plan", "proposed_with_steps", { ...planMin, steps: [] });
add("plan", "proposed_full", {
  ...planMin,
  detailInTurnItem: true,
  markdown: "# P",
  status: "active",
});

// ---------------------------------------------------------------------------------------------

const codecs = Object.fromEntries(
  Object.entries(schemas).map(([name, [stored, type]]) => [
    name,
    {
      decode: Schema.decodeUnknownExit(Schema.fromJsonString(stored)),
      encodeJson: Schema.encodeSync(stored),
      encodeWire: Schema.encodeSync(Schema.toCodecJson(type)),
    },
  ]),
);

const expected: Record<string, string | null> = {};
for (const { schema, name, payload } of cases) {
  if (name in expected) throw new Error(`duplicate case ${name}`);
  const codec = codecs[schema];
  const exit = codec.decode(payload);
  if (Exit.isFailure(exit)) {
    expected[name] = null;
    continue;
  }
  const wire = codec.encodeWire(exit.value);
  const json = codec.encodeJson(exit.value);
  if (JSON.stringify(wire) !== JSON.stringify(json)) {
    throw new Error(`wire and json encodes differ for ${name}`);
  }
  // Compact text, so number spelling and key order are compared exactly.
  expected[name] = JSON.stringify(wire);
}
const outDir = process.argv[2] ?? here;
fs.writeFileSync(path.join(outDir, "cases.json"), JSON.stringify(cases, null, 2) + "\n");
fs.writeFileSync(path.join(outDir, "expected.json"), JSON.stringify(expected, null, 2) + "\n");
console.log(
  `${cases.length} cases, ${Object.values(expected).filter((v) => v === null).length} rejected`,
);
