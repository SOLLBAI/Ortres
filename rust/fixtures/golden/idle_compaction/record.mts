// Records what Node's `idleCompactionWindow` and `resolveIdleCompaction` answer. From a checkout
// with dependencies installed, run:
//   node rust/fixtures/golden/idle_compaction/record.mts
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

type Any = any;
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../..");
const fromRoot = (file: string) => import(pathToFileURL(path.join(root, file)).href);

const Schema = await fromRoot("apps/server/node_modules/effect/dist/Schema.js");
const contracts = await fromRoot("packages/contracts/src/index.ts");
const { idleCompactionWindow } = await fromRoot(
  "apps/server/src/orchestration-v2/IdleCompaction.ts",
);

const NOW = Date.parse("2026-05-01T12:00:00.000Z");
const MINUTE = 60_000;
const at = (offset = 0) => new Date(NOW + offset).toISOString();
const claude = { instanceId: "claudeAgent", model: "claude-opus-5-5" };

const thread = (changes: Any = {}) => ({
  id: "idle-thread",
  projectId: "project",
  title: "Idle thread",
  createdBy: "user",
  creationSource: "web",
  providerInstanceId: "claudeAgent",
  modelSelection: claude,
  runtimeMode: "full-access",
  interactionMode: "default",
  branch: null,
  worktreePath: null,
  activeProviderThreadId: "provider-thread",
  lineage: { rootThreadId: "idle-thread", parentThreadId: null, relationshipToParent: null },
  forkedFrom: null,
  createdAt: at(-MINUTE),
  updatedAt: at(),
  archivedAt: null,
  settledOverride: null,
  settledAt: null,
  lastVisitedAt: at(),
  deletedAt: null,
  ...changes,
});
const run = (ordinal = 1, changes: Any = {}) => ({
  id: `run-${ordinal}`,
  threadId: "idle-thread",
  ordinal,
  providerInstanceId: "claudeAgent",
  modelSelection: claude,
  providerThreadId: "provider-thread",
  userMessageId: `message-${ordinal}`,
  rootNodeId: "root-node",
  activeAttemptId: null,
  status: "completed",
  requestedAt: at(-MINUTE),
  startedAt: at(-MINUTE),
  completedAt: at(),
  checkpointId: null,
  contextHandoffId: null,
  ...changes,
});
const message = (text = "Explain this code") => ({
  id: "message-1",
  threadId: "idle-thread",
  runId: "run-1",
  nodeId: "root-node",
  role: "user",
  text,
  attachments: [],
  streaming: false,
  createdBy: "user",
  creationSource: "web",
  createdAt: at(-MINUTE),
  updatedAt: at(-MINUTE),
});
const providerThread = (changes: Any = {}) => ({
  id: "provider-thread",
  driver: "claudeAgent",
  providerInstanceId: "claudeAgent",
  providerSessionId: null,
  appThreadId: "idle-thread",
  ownerNodeId: "root-node",
  nativeThreadRef: null,
  nativeConversationHeadRef: null,
  status: "idle",
  firstRunOrdinal: 1,
  lastRunOrdinal: 1,
  handoffIds: [],
  forkedFrom: null,
  pendingBackgroundTasks: [],
  createdAt: at(-MINUTE),
  updatedAt: at(),
  ...changes,
});
const usage = (changes: Any = {}) => ({
  usedTokens: 250_000,
  promptCacheExpiresAt: at(60 * MINUTE),
  updatedAt: at(),
  ...changes,
});
const turn = (ordinal: number, tokenUsage: Any, changes: Any = {}) => ({
  id: `provider-turn-${ordinal}`,
  providerThreadId: "provider-thread",
  nodeId: "root-node",
  runAttemptId: null,
  nativeTurnRef: null,
  ordinal,
  status: "completed",
  startedAt: at(-MINUTE),
  completedAt: at(),
  ...(tokenUsage === undefined ? {} : { tokenUsage }),
  ...changes,
});
const item = (type: string, changes: Any = {}) => ({
  id: "item-1",
  threadId: "idle-thread",
  runId: "run-1",
  nodeId: "item-node",
  providerThreadId: "provider-thread",
  providerTurnId: null,
  nativeItemRef: null,
  parentItemId: null,
  ordinal: 1,
  status: "running",
  title: "Work",
  startedAt: at(-MINUTE),
  completedAt: null,
  updatedAt: at(-MINUTE),
  type,
  ...changes,
});
const subagent = (origin: string) =>
  item("subagent", {
    subagentId: "item-node",
    origin,
    driver: "codex",
    providerInstanceId: "codex",
    childThreadId: "child",
    prompt: "Implement the feature",
    result: null,
  });
const request = (status: string) => ({
  id: "request-1",
  nodeId: "root-node",
  providerTurnId: null,
  nativeRequestRef: null,
  kind: "command",
  status,
  responseCapability: { type: "message" },
  createdAt: at(),
  resolvedAt: status === "pending" ? null : at(),
});
const transfer = (changes: Any = {}) => ({
  id: "transfer-1",
  type: "merge_back",
  sourceThreadId: "other",
  targetThreadId: "idle-thread",
  sourcePoint: { threadId: "other" },
  basePoint: null,
  sourceProviderInstanceId: "claudeAgent",
  targetProviderInstanceId: "claudeAgent",
  targetRunId: null,
  status: "pending",
  resolution: null,
  createdBy: "user",
  createdAt: at(),
  updatedAt: at(),
  consumedAt: null,
  error: null,
  ...changes,
});
const lineage = (changes: Any) => ({ lineage: { ...thread().lineage, ...changes } });

const windows: Record<string, Any> = {
  "a large idle context": {},
  "one token too few": { providerTurns: [turn(1, usage({ usedTokens: 199_999 }))] },
  "just enough tokens": { providerTurns: [turn(1, usage({ usedTokens: 200_000 }))] },
  "no expiry": { providerTurns: [turn(1, usage({ promptCacheExpiresAt: undefined }))] },
  "an expiry that is no date": {
    providerTurns: [turn(1, usage({ promptCacheExpiresAt: "tomorrow" }))],
  },
  "an expired cache": { providerTurns: [turn(1, usage({ promptCacheExpiresAt: at() }))] },
  "a cache about to expire": {
    providerTurns: [turn(1, usage({ promptCacheExpiresAt: at(MINUTE) }))],
  },
  "no usage": { providerTurns: [turn(1, undefined)] },
  "the usage that was updated last": {
    providerTurns: [
      turn(1, usage({ promptCacheExpiresAt: at(10 * MINUTE), updatedAt: at(5) })),
      turn(2, usage({ updatedAt: at(4) })),
      turn(3, usage({ promptCacheExpiresAt: at(20 * MINUTE), updatedAt: at(5) })),
      turn(4, undefined),
      turn(5, usage({ updatedAt: at(9) }), { providerThreadId: "other" }),
    ],
  },
  codex: { providerThreads: [providerThread({ driver: "codex" })] },
  "a switched instance": { thread: thread({ providerInstanceId: "codex" }) },
  "a provider thread of another instance": {
    providerThreads: [providerThread({ providerInstanceId: "claude-work" })],
  },
  "a run of another instance": { runs: [run(1, { providerInstanceId: "claude-work" })] },
  "a run of another provider thread": { runs: [run(1, { providerThreadId: "other" })] },
  "no active provider thread": { thread: thread({ activeProviderThreadId: null }) },
  "a compaction": { messages: [message(" /Compact\n")] },
  "a compaction with a hint": { messages: [message("/compact keep the plan")] },
  "no message": { messages: [] },
  "no run": { runs: [] },
  "a steered queued message": {
    runs: [run(), run(2, { status: "cancelled", startedAt: null })],
  },
  "a cancelled turn": { runs: [run(), run(2, { status: "cancelled" })] },
  "a failed turn": { runs: [run(1, { status: "failed" })] },
  "a completed turn without a time": { runs: [run(1, { completedAt: null })] },
  "an active run of a lower ordinal": {
    runs: [
      run(1, { id: "run-0", status: "running", completedAt: null }),
      run(2, { id: "run-1", userMessageId: "message-1" }),
    ],
    turnItems: [item("command_execution", { input: "sleep 9" })],
  },
  archived: { thread: thread({ archivedAt: at() }) },
  deleted: { thread: thread({ deletedAt: at() }) },
  settled: { thread: thread({ settledOverride: "settled", settledAt: at() }) },
  "kept active": { thread: thread({ settledOverride: "active" }) },
  snoozed: { thread: thread({ snoozedUntil: at(1), snoozedAt: at() }) },
  "awake again": { thread: thread({ snoozedUntil: at(), snoozedAt: at(-1) }) },
  "a side chat": { thread: thread(lineage({ relationshipToParent: "fork", sideChat: true })) },
  "a fork": { thread: thread(lineage({ relationshipToParent: "fork" })) },
  "a subagent": { thread: thread(lineage({ relationshipToParent: "subagent" })) },
  "a pending request": { runtimeRequests: [request("pending")] },
  "a resolved request": { runtimeRequests: [request("resolved")] },
  "a pending merge-back": { contextTransfers: [transfer()] },
  "a merge-back into another thread": { contextTransfers: [transfer({ targetThreadId: "x" })] },
  "a consumed merge-back": { contextTransfers: [transfer({ status: "consumed" })] },
  "a pending fork": { contextTransfers: [transfer({ type: "fork" })] },
  "a command in the background": {
    turnItems: [item("command_execution", { input: "sleep 9" })],
  },
  "a command of a rolled-back run": {
    runs: [
      run(1, { id: "run-0", status: "rolled_back" }),
      run(2, { id: "run-1", userMessageId: "message-1" }),
    ],
    turnItems: [item("command_execution", { input: "sleep 9", runId: "run-0" })],
  },
  "a subagent of the provider": { turnItems: [subagent("provider_native")] },
  "a delegated task": { turnItems: [subagent("app_owned")] },
  "a task of the provider thread": {
    providerThreads: [
      providerThread({ pendingBackgroundTasks: [{ taskId: "task-1", kind: "command" }] }),
    ],
  },
  "a task of another provider thread": {
    providerThreads: [
      providerThread(),
      providerThread({
        id: "other",
        pendingBackgroundTasks: [{ taskId: "task-1", kind: "command" }],
      }),
    ],
  },
};
const decode = Schema.decodeUnknownSync(contracts.OrchestrationV2ThreadProjectionJson);
const encode = Schema.encodeSync(contracts.OrchestrationV2ThreadProjectionJson);
const complete = (changes: Any) => ({
  thread: thread(),
  runs: [run()],
  messages: [message()],
  providerThreads: [providerThread()],
  providerTurns: [turn(1, usage())],
  runtimeRequests: [],
  turnItems: [],
  contextTransfers: [],
  attempts: [],
  nodes: [],
  subagents: [],
  providerSessions: [],
  plans: [],
  checkpointScopes: [],
  checkpoints: [],
  contextHandoffs: [],
  visibleTurnItems: [],
  updatedAt: at(),
  ...changes,
});

const configured = (config: Any, changes: Any = {}) => ({
  idleCompaction: "onReturn",
  providerInstances: { claude: { driver: "claudeAgent", config } },
  ...changes,
});
const mode = { idleCompaction: "off" };
const settings: Any[] = [
  { providerInstances: {} },
  { providerInstances: {}, compactIdleThreads: true },
  { providerInstances: {}, compactIdleThreads: false },
  { providerInstances: {}, compactIdleThreads: "off" },
  { providerInstances: {}, compactIdleThreads: true, idleCompaction: "off" },
  configured(undefined),
  configured(null),
  configured("off"),
  configured([]),
  configured({}),
  configured({ idleCompaction: "default" }),
  ...["onReturn", "beforeCacheExpires", "off", "never", null, 4].map((idleCompaction) =>
    configured({ idleCompaction }, { idleCompaction: "beforeCacheExpires" }),
  ),
  configured({ ...mode, enabled: "yes" }),
  configured({ ...mode, enabled: false }),
  configured({ ...mode, enabled: null }),
  configured({ ...mode, binaryPath: "" }),
  configured({ ...mode, binaryPath: 1 }),
  configured({ ...mode, homePath: {} }),
  configured({ ...mode, launchArgs: ["--chrome"] }),
  configured({ ...mode, customModels: ["one", { slug: "two" }] }),
  configured({ ...mode, customModels: [{ name: "Two" }] }),
  configured({ ...mode, customModels: "one" }),
  ...[" 300000 ", "", "99999", "1000000", "1000001", "030000", 300000].map((autoCompactWindow) =>
    configured({ ...mode, autoCompactWindow }),
  ),
  configured({ ...mode, unknown: true }),
];

const plain = (value: Any) => JSON.parse(JSON.stringify(value));
const lines = [
  ...Object.entries(windows).map(([name, changes]) => {
    const records = decode(plain(complete(changes)));
    return { name, records: encode(records), window: idleCompactionWindow(records, NOW) };
  }),
  ...settings.map((given) => ({
    settings: plain(given),
    mode: contracts.resolveIdleCompaction(plain(given), "claude"),
  })),
];
fs.writeFileSync(
  path.join(here, "node.jsonl"),
  lines.map((line) => `${JSON.stringify(line)}\n`).join(""),
);
console.log(`${lines.length} cases`);
