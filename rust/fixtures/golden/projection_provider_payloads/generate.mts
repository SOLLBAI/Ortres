// Regenerates rust/fixtures/golden/projection_provider_payloads from the real contracts.
// From a checkout with dependencies installed (`pnpm install` done), run:
//   node rust/fixtures/golden/projection_provider_payloads/generate.mts
// and format the output with `vp fmt rust/fixtures/golden/projection_provider_payloads`.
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
  provider_session: [
    contracts.OrchestrationV2ProviderSessionJson,
    contracts.OrchestrationV2ProviderSession,
  ],
  provider_thread: [
    contracts.OrchestrationV2ProviderThreadJson,
    contracts.OrchestrationV2ProviderThread,
  ],
  provider_turn: [contracts.OrchestrationV2ProviderTurnJson, contracts.OrchestrationV2ProviderTurn],
  runtime_request: [
    contracts.OrchestrationV2RuntimeRequestJson,
    contracts.OrchestrationV2RuntimeRequest,
  ],
  checkpoint_scope: [
    contracts.OrchestrationV2CheckpointScopeJson,
    contracts.OrchestrationV2CheckpointScope,
  ],
  checkpoint: [contracts.OrchestrationV2CheckpointJson, contracts.OrchestrationV2Checkpoint],
  context_handoff: [
    contracts.OrchestrationV2ContextHandoffJson,
    contracts.OrchestrationV2ContextHandoff,
  ],
  context_transfer: [
    contracts.OrchestrationV2ContextTransferJson,
    contracts.OrchestrationV2ContextTransfer,
  ],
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
// Provider session

const capabilities: Any = {
  sessions: {
    supportsMultipleProviderThreadsPerSession: true,
    supportsModelSwitchInSession: false,
    supportsProviderSwitchingViaHandoff: true,
    supportsRuntimeModeSwitchInSession: false,
    pendingRequestsSurviveRestart: true,
  },
  threads: {
    canCreateEmptyThread: true,
    canReadThreadSnapshot: true,
    canRollbackThread: false,
    canForkThread: true,
    canForkFromTurn: false,
    canForkFromSubagentThread: true,
    exposesNativeThreadId: true,
  },
  turns: {
    exposesNativeTurnId: true,
    emitsTurnStarted: true,
    emitsTurnCompleted: true,
    supportsInterrupt: true,
    supportsActiveSteering: false,
    supportsSteeringByInterruptRestart: true,
    supportsQueuedMessages: true,
    terminalStatusQuality: "strong",
  },
  streaming: {
    streamsAssistantText: true,
    streamsReasoning: true,
    streamsToolOutput: false,
    streamsPlanText: true,
    emitsMessageCompleted: true,
  },
  tools: {
    exposesToolItemIds: true,
    emitsToolStarted: true,
    emitsToolCompleted: true,
    emitsToolOutput: false,
    supportsMcpTools: true,
    supportsDynamicToolCallbacks: false,
  },
  approvals: {
    supportsCommandApproval: true,
    supportsFileReadApproval: false,
    supportsFileChangeApproval: true,
    supportsApplyPatchApproval: false,
    approvalsHaveNativeRequestIds: true,
    approvalCallbacksAreLiveOnly: true,
    approvalsCanOriginateFromSubagents: false,
  },
  planning: {
    emitsPlanUpdated: true,
    emitsTodoList: true,
    emitsProposedPlan: false,
    supportsStructuredQuestions: true,
    planDeltasHaveItemIds: false,
  },
  subagents: {
    supportsSubagents: true,
    exposesSubagentThreadIds: true,
    emitsSubagentLifecycle: false,
    canWaitForSubagents: true,
    canCloseSubagents: false,
    canForkSubagentThread: false,
  },
  context: {
    acceptsSystemContext: true,
    acceptsDeveloperContext: false,
    acceptsSyntheticUserContext: true,
    canGenerateSummaries: true,
    canConsumeHandoffSummaries: true,
    supportsDeltaHandoff: false,
    supportsFullThreadHandoff: true,
    maxRecommendedHandoffChars: null,
  },
  checkpointing: {
    appCanCheckpointFilesystem: true,
    supportsNestedCheckpointScopes: true,
    providerCanRollbackConversation: false,
    providerRollbackReturnsSnapshot: false,
    providerCanReadConversationSnapshot: true,
  },
  identity: {
    nativeThreadIds: "strong",
    nativeTurnIds: "weak",
    nativeItemIds: "none",
    nativeRequestIds: "strong",
  },
};
const capabilitiesFull: Any = {
  ...capabilities,
  threads: { ...capabilities.threads, canForkWhileSourceRunning: true, extra: 1 },
  turns: {
    supportsNativeGoals: true,
    ...capabilities.turns,
    supportsNativeResume: false,
    activeSteeringInterruptsTools: true,
    activeSteeringAcceptsAttachments: false,
    activeSteeringDuringCompaction: true,
  },
  tools: { ...capabilities.tools, supportsBackgroundWait: true, readsMcpServerInstructions: false },
  context: { ...capabilities.context, maxRecommendedHandoffChars: 4000 },
  runtimePolicy: { enforcement: "native" },
};
const sessionMin: Any = {
  id: "ps:1",
  driver: "codex",
  providerInstanceId: "codex",
  status: "ready",
  cwd: "/repo",
  model: null,
  capabilities,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
  lastError: null,
};
const sessionFull: Any = {
  id: " ps:1 ",
  driver: " claude ",
  providerInstanceId: "claude_work",
  status: "error",
  cwd: " /repo ",
  model: " opus ",
  capabilities: capabilitiesFull,
  extensionStatuses: [
    { key: " k ", text: " Loading plugins " },
    { key: "x".repeat(256), text: "t" },
  ],
  startupPhase: " plugins ",
  startupPhaseThreadId: " thread:1 ",
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:01.000Z",
  lastError: " boom ",
};
shapeCases(
  "provider_session",
  sessionMin,
  sessionFull,
  { createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T03:00:01.25+03:00" },
  {
    bad_status: { ...sessionMin, status: "busy" },
    blank_cwd: { ...sessionMin, cwd: "  " },
    capabilities_missing: without(sessionMin, "capabilities"),
    capability_missing: {
      ...sessionMin,
      capabilities: {
        ...capabilities,
        sessions: without(capabilities.sessions, "supportsModelSwitchInSession"),
      },
    },
    bad_quality: {
      ...sessionMin,
      capabilities: {
        ...capabilities,
        turns: { ...capabilities.turns, terminalStatusQuality: "ok" },
      },
    },
    bad_enforcement: {
      ...sessionMin,
      capabilities: { ...capabilities, runtimePolicy: { enforcement: "none" } },
    },
    extension_key_empty: { ...sessionMin, extensionStatuses: [{ key: "", text: "t" }] },
    extension_key_long: { ...sessionMin, extensionStatuses: [{ key: "x".repeat(257), text: "t" }] },
    extension_text_long: {
      ...sessionMin,
      extensionStatuses: [{ key: "k", text: "t".repeat(4097) }],
    },
    extensions_too_many: {
      ...sessionMin,
      extensionStatuses: Array.from({ length: 33 }, () => ({ key: "k", text: "t" })),
    },
    extensions_null: { ...sessionMin, extensionStatuses: null },
    startup_phase_long: { ...sessionMin, startupPhase: "p".repeat(65) },
    last_error_missing: without(sessionMin, "lastError"),
    created_invalid: { ...sessionMin, createdAt: "x" },
  },
);
add("provider_session", "extension_text_padded", {
  ...sessionMin,
  extensionStatuses: [{ key: " ", text: `  ${"t".repeat(4096)}  ` }],
});
add("provider_session", "extension_key_astral", {
  ...sessionMin,
  extensionStatuses: [{ key: "\u{1F600}".repeat(128), text: "t" }],
});
add("provider_session", "extension_key_astral_long", {
  ...sessionMin,
  extensionStatuses: [{ key: `a${"\u{1F600}".repeat(128)}`, text: "t" }],
});
add("provider_session", "extensions_max", {
  ...sessionMin,
  extensionStatuses: Array.from({ length: 32 }, (_, i) => ({ key: `k${i}`, text: "t" })),
});
add("provider_session", "startup_phase_padded", {
  ...sessionMin,
  startupPhase: ` ${"p".repeat(64)} `,
});
add("provider_session", "max_handoff_zero", {
  ...sessionMin,
  capabilities: {
    ...capabilities,
    context: { ...capabilities.context, maxRecommendedHandoffChars: 0 },
  },
});

// ---------------------------------------------------------------------------------------------
// Provider thread

const threadMin: Any = {
  id: "pt:1",
  driver: "codex",
  providerInstanceId: "codex",
  providerSessionId: null,
  appThreadId: null,
  ownerNodeId: null,
  nativeThreadRef: null,
  nativeConversationHeadRef: null,
  status: "not_loaded",
  firstRunOrdinal: null,
  lastRunOrdinal: null,
  handoffIds: [],
  forkedFrom: null,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
};
const threadFull: Any = {
  id: " pt:1 ",
  driver: "claude",
  providerInstanceId: " claude ",
  providerSessionId: " ps:1 ",
  appThreadId: "thread:1",
  ownerNodeId: "node:1",
  nativeThreadRef: providerRefFull,
  nativeConversationHeadRef: providerRef,
  status: "active",
  firstRunOrdinal: 1,
  lastRunOrdinal: 3,
  handoffIds: [" h:1 ", "h:2"],
  forkedFrom: { providerThreadId: " pt:0 ", providerTurnId: "pturn:0", checkpointId: "cp:0", x: 1 },
  pendingBackgroundTasks: [
    {
      command: " npm run dev ",
      itemId: " item:1 ",
      sourceThreadId: "thread:1",
      taskId: " t1 ",
      description: " Dev server ",
      parentTaskId: "t0",
      nativeItemId: "n1",
      runId: "run:1",
      awaited: true,
      kind: "command",
    },
    {
      kind: "subagent",
      taskId: "t2",
      providerInstanceId: " claude ",
      childThreadId: " thread:2 ",
    },
    { taskId: "t3", kind: "monitor" },
    { taskId: "t4", kind: "background_task", providerInstanceId: "ignored" },
  ],
  contextUsage: {
    usedTokens: 10,
    totalProcessedTokens: 20,
    maxTokens: 200000,
    inputTokens: 1,
    cachedInputTokens: 2,
    outputTokens: 3,
    reasoningOutputTokens: 4,
    lastUsedTokens: 5,
    lastInputTokens: 6,
    lastCachedInputTokens: 7,
    lastOutputTokens: 8,
    lastReasoningOutputTokens: 9,
    toolUses: 10,
    durationMs: 11,
    compactsAutomatically: true,
    autoCompactThreshold: 12,
    cost: { amount: 0.25, currency: " USD " },
  },
  nativeMetadata: {
    cursorStoreCwd: " /c ",
    modelSelection: model,
    title: " T ",
    updatedAt: null,
    itemIdentityVersion: 2,
    forkHeadMessageId: " m ",
    claudeAttachmentBudget: { bytesUsed: 1, pagesUsed: 0, x: 1 },
  },
  goal: {
    objective: " Ship ",
    status: "active",
    tokensUsed: 1,
    tokenBudget: null,
    timeUsedSeconds: 2,
    checks: 3,
    lastCheck: " ok ",
  },
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:01.000Z",
};
shapeCases(
  "provider_thread",
  threadMin,
  threadFull,
  { createdAt: "2026-01-01T00:00:00Z", updatedAt: "2025-12-31T23:00:01-01:00" },
  {
    bad_status: { ...threadMin, status: "open" },
    handoff_ids_missing: without(threadMin, "handoffIds"),
    first_ordinal_zero: { ...threadMin, firstRunOrdinal: 0 },
    bad_forked_from: { ...threadMin, forkedFrom: { providerTurnId: "x" } },
    bad_pending_task: { ...threadMin, pendingBackgroundTasks: [{ kind: "command" }] },
    pending_known_kind_bad_field: {
      ...threadMin,
      pendingBackgroundTasks: [{ kind: "subagent", taskId: "t", childThreadId: " " }],
    },
    bad_context_usage: { ...threadMin, contextUsage: { usedTokens: -1 } },
    bad_cost_currency: {
      ...threadMin,
      contextUsage: { usedTokens: 1, cost: { amount: 1, currency: "c".repeat(33) } },
    },
    bad_identity_version: { ...threadMin, nativeMetadata: { itemIdentityVersion: 1 } },
    bad_goal: { ...threadMin, goal: { objective: "x", status: "done" } },
    pending_null: { ...threadMin, pendingBackgroundTasks: null },
  },
);
add("provider_thread", "defaults_explicit_null", {
  ...threadMin,
  contextUsage: null,
  nativeMetadata: null,
  goal: null,
  pendingBackgroundTasks: [],
});
add("provider_thread", "pending_unknown_kind", {
  ...threadMin,
  pendingBackgroundTasks: [
    { kind: "future", taskId: " t ", description: " d ", parentTaskId: "p", command: "c" },
    { taskId: "t2", itemId: "i" },
  ],
});
add("provider_thread", "pending_unknown_kind_bad_field", {
  ...threadMin,
  pendingBackgroundTasks: [{ kind: "future", taskId: "t", command: 1 }],
});
add("provider_thread", "native_metadata_empty", { ...threadMin, nativeMetadata: {} });
add("provider_thread", "native_metadata_identity_float", {
  ...threadMin,
  nativeMetadata: { itemIdentityVersion: 2.0 },
});
add("provider_thread", "context_usage_cost_number", {
  ...threadMin,
  contextUsage: { usedTokens: 0, cost: { amount: -1.5, currency: "EUR" } },
});
add("provider_thread", "context_usage_max_zero", {
  ...threadMin,
  contextUsage: { usedTokens: 0, maxTokens: 0 },
});
add("provider_thread", "goal_min", { ...threadMin, goal: { objective: "o", status: "complete" } });
const rawThread = JSON.stringify(threadMin).slice(0, -1);
add(
  "provider_thread",
  "cost_raw_tiny",
  `${rawThread},"contextUsage":{"usedTokens":0,"cost":{"amount":1e-7,"currency":"USD"}}}`,
);
add(
  "provider_thread",
  "cost_raw_integral",
  `${rawThread},"contextUsage":{"usedTokens":0,"cost":{"amount":2.0,"currency":"USD"}}}`,
);

// ---------------------------------------------------------------------------------------------
// Provider turn

const turnMin: Any = {
  id: "pturn:1",
  providerThreadId: "pt:1",
  nodeId: "node:1",
  runAttemptId: null,
  nativeTurnRef: null,
  ordinal: 1,
  status: "pending",
  startedAt: null,
  completedAt: null,
};
const turnFull: Any = {
  id: " pturn:1 ",
  providerThreadId: "pt:1",
  nodeId: " node:1 ",
  runAttemptId: "attempt:1",
  nativeTurnRef: providerRefFull,
  nativeThreadRef: providerRef,
  ordinal: 4,
  status: "interrupted",
  startedAt: "2026-01-01T00:00:00.000Z",
  completedAt: "2026-01-01T00:00:01.000Z",
  tokenUsage: {
    usedTokens: 10,
    maxTokens: null,
    inputTokens: 1,
    cachedInputTokens: 2,
    outputTokens: 3,
    reasoningOutputTokens: 4,
    promptCacheTtlMs: 300000,
    autoCompactThreshold: 5,
    promptCacheExpiresAt: "later",
    updatedAt: "not a date",
  },
  turnTokenUsage: {
    outputTokens: 2,
    inputTokens: 1,
    usageStatus: "complete",
    usageScope: "main_agent",
    cachedInputTokens: 0,
    cacheCreationTokens: 1,
    reasoningTokens: 2,
    hasSubagents: true,
    models: [" opus ", "haiku"],
    localCommand: false,
    otherUsage: { inputTokens: 5, outputTokens: 6 },
  },
  model: " opus ",
  promptDropped: true,
};
shapeCases(
  "provider_turn",
  turnMin,
  turnFull,
  { startedAt: "2026-01-01T00:00:00Z", completedAt: "2026-01-01T00:30:01+00:30" },
  {
    bad_status: { ...turnMin, status: "waiting" },
    ordinal_zero: { ...turnMin, ordinal: 0 },
    node_null: { ...turnMin, nodeId: null },
    native_thread_null: { ...turnMin, nativeThreadRef: null },
    prompt_dropped_false: { ...turnMin, promptDropped: false },
    token_usage_no_updated: { ...turnMin, tokenUsage: { usedTokens: 1 } },
    turn_usage_complete_no_input: {
      ...turnMin,
      turnTokenUsage: {
        usageScope: "main_agent",
        hasSubagents: false,
        usageStatus: "complete",
        outputTokens: 1,
      },
    },
    turn_usage_bad_scope: {
      ...turnMin,
      turnTokenUsage: { usageScope: "all", hasSubagents: false, usageStatus: "partial" },
    },
    turn_usage_bad_status: {
      ...turnMin,
      turnTokenUsage: { usageScope: "main_agent", hasSubagents: false, usageStatus: "done" },
    },
    blank_model: { ...turnMin, model: " " },
  },
);
add("provider_turn", "turn_usage_partial", {
  ...turnMin,
  turnTokenUsage: {
    usageStatus: "partial",
    hasSubagents: false,
    usageScope: "main_agent",
    outputTokens: 3,
  },
});
add("provider_turn", "turn_usage_unavailable", {
  ...turnMin,
  turnTokenUsage: { usageScope: "main_agent", hasSubagents: true, usageStatus: "unavailable" },
});
add("provider_turn", "token_usage_max_number", {
  ...turnMin,
  tokenUsage: { usedTokens: 0, maxTokens: 7, updatedAt: "" },
});

// ---------------------------------------------------------------------------------------------
// Runtime request

const requestMin: Any = {
  id: "req:1",
  nodeId: "node:1",
  providerTurnId: null,
  nativeRequestRef: null,
  kind: "command",
  status: "pending",
  responseCapability: { type: "message" },
  createdAt: "2026-01-01T00:00:00.000Z",
  resolvedAt: null,
};
const requestFull: Any = {
  id: " req:1 ",
  nodeId: "node:1",
  providerTurnId: " pturn:1 ",
  nativeRequestRef: providerRefFull,
  kind: "user_input",
  status: "resolved",
  responseCapability: { supportsFeedback: true, providerSessionId: " ps:1 ", type: "live", x: 1 },
  createdAt: "2026-01-01T00:00:00.000Z",
  resolvedAt: "2026-01-01T00:00:01.000Z",
  decision: "acceptForSession",
  feedback: " why ",
  answers: { q2: ["a", 1.5], "1": null, q1: { z: 1, "2": true } },
};
shapeCases(
  "runtime_request",
  requestMin,
  requestFull,
  { createdAt: "2026-01-01T00:00:00Z", resolvedAt: "2026-01-01T00:00:01.000001Z" },
  {
    bad_kind: { ...requestMin, kind: "exec" },
    bad_status: { ...requestMin, status: "open" },
    bad_capability: { ...requestMin, responseCapability: { type: "live" } },
    capability_missing: without(requestMin, "responseCapability"),
    bad_decision: { ...requestMin, decision: "maybe" },
    answers_array: { ...requestMin, answers: [1] },
    not_resumable_no_reason: { ...requestMin, responseCapability: { type: "not_resumable" } },
  },
);
for (const kind of [
  "file-read",
  "file-change",
  "mcp-elicitation",
  "permission",
  "dynamic_tool_call",
  "auth_refresh",
]) {
  add("runtime_request", `kind_${kind}`, { ...requestMin, kind });
}
add("runtime_request", "not_resumable", {
  ...requestMin,
  responseCapability: { reason: "", type: "not_resumable" },
});
add("runtime_request", "live_min", {
  ...requestMin,
  responseCapability: { type: "live", providerSessionId: "ps:1" },
});
const rawRequest = JSON.stringify(requestMin).slice(0, -1);
add("runtime_request", "answers_raw_bigint", `${rawRequest},"answers":{"a":12345678901234567890}}`);

// ---------------------------------------------------------------------------------------------
// Checkpoint scope

const scopeMin: Any = {
  id: "scope:1",
  threadId: "thread:1",
  runId: null,
  nodeId: "node:1",
  parentScopeId: null,
  providerThreadId: null,
  kind: "root_run",
  ordinalWithinParent: 0,
  advancesAppRunCount: true,
  cwd: "/repo",
  createdAt: "2026-01-01T00:00:00.000Z",
};
const scopeFull: Any = {
  id: " scope:2 ",
  threadId: "thread:1",
  runId: " run:1 ",
  nodeId: "node:1",
  parentScopeId: "scope:1",
  providerThreadId: "pt:1",
  kind: "manual",
  ordinalWithinParent: 3,
  advancesAppRunCount: false,
  cwd: " /repo/sub ",
  label: " sub ",
  repositoryPath: " sub ",
  createdAt: "2026-01-01T00:00:00.000Z",
};
shapeCases(
  "checkpoint_scope",
  scopeMin,
  scopeFull,
  { createdAt: "2026-01-01T07:00:00+07:00" },
  {
    bad_kind: { ...scopeMin, kind: "repository" },
    ordinal_negative: { ...scopeMin, ordinalWithinParent: -1 },
    advances_missing: without(scopeMin, "advancesAppRunCount"),
    blank_label: { ...scopeMin, label: " " },
    label_null: { ...scopeMin, label: null },
    created_invalid: { ...scopeMin, createdAt: "2026-13-01T00:00:00Z" },
  },
);

// ---------------------------------------------------------------------------------------------
// Checkpoint

const checkpointMin: Any = {
  id: "cp:1",
  threadId: "thread:1",
  scopeId: "scope:1",
  runId: null,
  nodeId: "node:1",
  parentCheckpointId: null,
  ordinalWithinScope: 0,
  appRunOrdinal: null,
  ref: "refs/ortres/cp1",
  status: "ready",
  files: [],
  capturedAt: "2026-01-01T00:00:00.000Z",
};
const checkpointFull: Any = {
  id: " cp:2 ",
  threadId: "thread:1",
  scopeId: " scope:1 ",
  runId: "run:1",
  nodeId: "node:1",
  parentCheckpointId: "cp:1",
  ordinalWithinScope: 2,
  appRunOrdinal: 1,
  ref: " refs/ortres/cp2 ",
  status: "stale",
  files: [
    { path: " a b ", kind: " modified ", additions: 1, deletions: 2, x: 1 },
    { path: "c", kind: "added", additions: 0, deletions: 0 },
  ],
  filesTotal: { count: 5, additions: 3, deletions: 4 },
  capturedAt: "2026-01-01T00:00:00.000Z",
};
shapeCases(
  "checkpoint",
  checkpointMin,
  checkpointFull,
  { capturedAt: "2026-01-01T00:00:00.999999Z" },
  {
    bad_status: { ...checkpointMin, status: "ok" },
    files_missing: without(checkpointMin, "files"),
    empty_path: {
      ...checkpointMin,
      files: [{ path: "", kind: "m", additions: 0, deletions: 0 }],
    },
    app_run_zero: { ...checkpointMin, appRunOrdinal: 0 },
    blank_ref: { ...checkpointMin, ref: " " },
    bad_totals: { ...checkpointMin, filesTotal: { count: 1, additions: 0 } },
    totals_null: { ...checkpointMin, filesTotal: null },
  },
);

// ---------------------------------------------------------------------------------------------
// Context handoff

const historyMessage = {
  role: "assistant",
  text: " t ",
  runStatus: " completed ",
  threadId: " thread:1 ",
  runId: null,
  itemId: " item:1 ",
  providerThreadId: "pt:1",
  status: " done ",
  kind: " k ",
};
const handoffMin: Any = {
  id: "h:1",
  threadId: "thread:1",
  targetRunId: "run:2",
  fromProviderThreadIds: [],
  toProviderThreadId: "pt:2",
  coveredRunOrdinals: { from: 1, to: 1 },
  strategy: "manual_context",
  status: "pending",
  summaryMessageId: null,
  summaryText: "",
  createdByProviderInstanceId: null,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
};
const handoffFull: Any = {
  id: " h:1 ",
  transferId: " ct:1 ",
  threadId: "thread:1",
  targetRunId: "run:2",
  fromProviderThreadIds: [" pt:1 "],
  toProviderThreadId: "pt:2",
  coveredRunOrdinals: { to: 3, from: 1, x: 1 },
  strategy: "fork_delta_summary",
  status: "ready",
  summaryMessageId: " msg:1 ",
  summaryText: " sum ",
  history: {
    messages: [historyMessage, { ...historyMessage, role: "user", runStatus: undefined }],
    coverage: "full",
    omittedItems: 2,
    omittedItemIds: [" item:9 "],
  },
  delivery: {
    nativeThreadId: " n ",
    status: "inline",
    itemIds: [" item:1 "],
    omittedItemIds: ["item:2"],
  },
  detailInTurnItem: true,
  createdByProviderInstanceId: " claude ",
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:01.000Z",
};
shapeCases(
  "context_handoff",
  handoffMin,
  handoffFull,
  { createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:01.5Z" },
  {
    bad_strategy: { ...handoffMin, strategy: "magic" },
    bad_status: { ...handoffMin, status: "done" },
    covered_zero: { ...handoffMin, coveredRunOrdinals: { from: 0, to: 1 } },
    covered_missing: without(handoffMin, "coveredRunOrdinals"),
    target_run_null: { ...handoffMin, targetRunId: null },
    bad_history_role: {
      ...handoffMin,
      history: { messages: [{ ...historyMessage, role: "system" }], coverage: "", omittedItems: 0 },
    },
    bad_delivery_status: {
      ...handoffMin,
      delivery: { nativeThreadId: "n", status: "sent", itemIds: [] },
    },
    detail_false: { ...handoffMin, detailInTurnItem: false },
  },
);
add("context_handoff", "transfer_null", { ...handoffMin, transferId: null });
add("context_handoff", "history_min", {
  ...handoffMin,
  history: { messages: [], coverage: "", omittedItems: 0 },
});

// ---------------------------------------------------------------------------------------------
// Context transfer

const transferMin: Any = {
  id: "ct:1",
  type: "fork",
  sourceThreadId: "thread:1",
  targetThreadId: "thread:2",
  sourcePoint: { threadId: "thread:1" },
  basePoint: null,
  sourceProviderInstanceId: null,
  targetProviderInstanceId: null,
  targetRunId: null,
  status: "pending",
  resolution: null,
  createdBy: "user",
  error: null,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
  consumedAt: null,
};
const transferFull: Any = {
  id: " ct:1 ",
  type: "subagent_result",
  sourceThreadId: "thread:1",
  targetThreadId: "thread:2",
  sourcePoint: {
    providerTurnRef: providerRef,
    threadId: " thread:1 ",
    runId: "run:1",
    checkpointId: "cp:1",
    turnItemId: "item:1",
    providerThreadRef: providerRefFull,
    x: 1,
  },
  basePoint: { threadId: "thread:0", runId: " run:0 " },
  sourceProviderInstanceId: " codex ",
  sourceTokenUsage: { updatedAt: "u", usedTokens: 5, maxTokens: 10 },
  targetProviderInstanceId: "claude",
  targetRunId: "run:2",
  status: "consumed",
  resolution: { strategy: "native_fork", providerThreadRef: providerRef },
  createdBy: "system",
  error: " e ",
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:01.000Z",
  consumedAt: "2026-01-01T00:00:02.000Z",
};
shapeCases(
  "context_transfer",
  transferMin,
  transferFull,
  {
    createdAt: "2026-01-01T00:00:00Z",
    updatedAt: "2026-01-01T00:00:01.000+00:00",
    consumedAt: "2026-01-01T01:00:02+01:00",
  },
  {
    bad_type: { ...transferMin, type: "copy" },
    bad_status: { ...transferMin, status: "done" },
    bad_actor: { ...transferMin, createdBy: "bot" },
    source_point_missing_thread: { ...transferMin, sourcePoint: { runId: "r" } },
    bad_resolution: { ...transferMin, resolution: { strategy: "native_fork" } },
    bad_resolution_strategy: {
      ...transferMin,
      resolution: { strategy: "magic", contextHandoffId: "h" },
    },
    consumed_missing: without(transferMin, "consumedAt"),
    consumed_invalid: { ...transferMin, consumedAt: "soon" },
  },
);
for (const strategy of [
  "portable_context",
  "delta_context",
  "fork_delta_context",
  "checkpoint_context",
]) {
  add("context_transfer", `resolution_${strategy}`, {
    ...transferMin,
    status: "resolved_portable",
    resolution: { contextHandoffId: " h:1 ", strategy },
  });
}
add("context_transfer", "source_point_ref_null", {
  ...transferMin,
  sourcePoint: { threadId: "t", providerThreadRef: null },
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
