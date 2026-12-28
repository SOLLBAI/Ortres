// Runs Node's real CheckpointService, CheckpointCaptureService and ProjectionStore on in-memory
// databases, over a scripted CheckpointStore and WorkspaceFolders, and records each step with what
// came of it. From a checkout with dependencies installed, run:
//   node rust/fixtures/golden/checkpoint_capture/record.mts
import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

type Any = any;
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../../../..");
const fromRoot = (file: string) => import(pathToFileURL(path.join(root, file)).href);
const modules = "apps/server/node_modules";
const effect = (module: string) => fromRoot(`${modules}/effect/dist/${module}.js`);
const v2 = (module: string) => fromRoot(`apps/server/src/orchestration-v2/${module}.ts`);

const Clock = await effect("Clock");
const DateTime = await effect("DateTime");
const Effect = await effect("Effect");
const Layer = await effect("Layer");
const References = await effect("References");
const Schema = await effect("Schema");
const contracts = await fromRoot("packages/contracts/src/index.ts");
const NodeCrypto = await fromRoot(`${modules}/@effect/platform-node/dist/NodeCrypto.js`);
const NodeServices = await fromRoot(`${modules}/@effect/platform-node/dist/NodeServices.js`);
const Sqlite = await fromRoot("apps/server/src/persistence/Sqlite.ts");
const CheckpointStore = await fromRoot("apps/server/src/checkpointing/CheckpointStore.ts");
const WorkspaceFolders = await fromRoot("apps/server/src/workspace/WorkspaceFolders.ts");
const IdAllocator = await fromRoot("packages/provider-core/src/server/IdAllocator.ts");
const CheckpointCaptureService = await v2("CheckpointCaptureService");
const CheckpointService = await v2("CheckpointService");
const EventSink = await v2("EventSink");
const ProjectionStore = await v2("ProjectionStore");
const ThreadCommandExecutor = await v2("ThreadCommandExecutor");

const START = Date.parse("2026-05-01T00:00:00.000Z");
const at = (seconds: number) => new Date(START + seconds * 1000).toISOString();

// ---- The records ----

const THREAD = "thread-1";
const ROOT_SCOPE = "scope-root";
const PROVIDER_THREAD = "provider-thread-1";
let eventCount = 0;
const event = (type: string, payload: Any, extra: Any = {}) => ({
  id: `seed-${++eventCount}`,
  type,
  threadId: THREAD,
  occurredAt: at(0),
  payload,
  ...extra,
});
const thread = (changes: Any = {}) =>
  event("thread.created", {
    createdBy: "user",
    creationSource: "web",
    id: THREAD,
    projectId: "project-1",
    title: "Capture",
    providerInstanceId: "codex",
    modelSelection: { instanceId: "codex", model: "gpt-5.4" },
    runtimeMode: "full-access",
    interactionMode: "default",
    branch: null,
    worktreePath: null,
    activeProviderThreadId: null,
    lineage: { parentThreadId: null, relationshipToParent: null, rootThreadId: THREAD },
    forkedFrom: null,
    createdAt: at(0),
    updatedAt: at(0),
    archivedAt: null,
    settledOverride: null,
    settledAt: null,
    lastVisitedAt: null,
    deletedAt: null,
    ...changes,
  });
const providerThread = () =>
  event("provider-thread.updated", {
    id: PROVIDER_THREAD,
    driver: "codex",
    providerInstanceId: "codex-work",
    providerSessionId: null,
    appThreadId: THREAD,
    ownerNodeId: null,
    nativeThreadRef: null,
    nativeConversationHeadRef: null,
    status: "idle",
    firstRunOrdinal: 1,
    lastRunOrdinal: 1,
    handoffIds: [],
    forkedFrom: null,
    createdAt: at(0),
    updatedAt: at(0),
  });
const rootScope = (ordinal = 1, changes: Any = {}) => ({
  id: ROOT_SCOPE,
  threadId: THREAD,
  runId: `run-${ordinal}`,
  nodeId: `node-${ordinal}`,
  parentScopeId: null,
  providerThreadId: PROVIDER_THREAD,
  kind: "root_run",
  ordinalWithinParent: 0,
  advancesAppRunCount: true,
  cwd: "/work/shop",
  createdAt: at(0),
  ...changes,
});
const scopeCreated = (scope: Any) => event("checkpoint-scope.created", scope);
const run = (ordinal: number, status: string, changes: Any = {}) =>
  event("run.updated", {
    id: `run-${ordinal}`,
    threadId: THREAD,
    ordinal,
    providerInstanceId: "codex-work",
    modelSelection: { instanceId: "codex-work", model: "gpt-5.4" },
    providerThreadId: PROVIDER_THREAD,
    userMessageId: `message-${ordinal}`,
    rootNodeId: `node-${ordinal}`,
    activeAttemptId: `attempt-${ordinal}`,
    status,
    requestedAt: at(ordinal * 100),
    startedAt: at(ordinal * 100 + 1),
    completedAt: status === "waiting" || status === "running" ? null : at(ordinal * 100 + 50),
    checkpointId: null,
    contextHandoffId: null,
    ...changes,
  });
const node = (ordinal: number, status: string, changes: Any = {}) =>
  event("node.updated", {
    id: `node-${ordinal}`,
    threadId: THREAD,
    runId: `run-${ordinal}`,
    parentNodeId: null,
    rootNodeId: `node-${ordinal}`,
    kind: "root_turn",
    status,
    countsForRun: true,
    providerThreadId: PROVIDER_THREAD,
    providerTurnId: `turn-${ordinal}`,
    nativeItemRef: null,
    runtimeRequestId: null,
    checkpointScopeId: ROOT_SCOPE,
    startedAt: at(ordinal * 100 + 1),
    completedAt: status === "waiting" ? null : at(ordinal * 100 + 50),
    ...changes,
  });
const stopItem = (ordinal: number, type: string, message: string) =>
  event("turn-item.updated", {
    id: `item-${ordinal}-${type}`,
    threadId: THREAD,
    runId: `run-${ordinal}`,
    nodeId: `node-${ordinal}`,
    providerThreadId: PROVIDER_THREAD,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 1,
    status: "completed",
    title: "Stop",
    startedAt: at(1),
    completedAt: at(1),
    updatedAt: at(1),
    type,
    message,
  });

// ---- The steps ----

const settled = (ordinal: number, status = "completed", changes: Any = {}) => [
  run(ordinal, status, changes),
  node(ordinal, status),
];
const seeded = (...events: Any[]) => ({
  op: "apply",
  events: [thread(), providerThread(), scopeCreated(rootScope()), ...events],
});
const apply = (...events: Any[]) => ({ op: "apply", events });
const git = (folders: Any) => ({ op: "git", folders });
/** `worktreePath` threads reach the repositories of a task folder, and the others tracked folders. */
const folders = (...list: Any[]) => ({ op: "folders", folders: list });
const tracked = (name: string, repository = true) => ({
  name,
  path: `/work/${name}`,
  isGitRepository: repository,
});
const now = (seconds: number) => ({ op: "now", now: at(seconds) });
const baseline = (ordinal: number, changes: Any = {}) => ({
  op: "captureBaseline",
  scope: rootScope(ordinal + 1),
  ordinalWithinScope: ordinal,
  thread: { projectId: "project-1", worktreePath: null },
  ...changes,
});
const execute = (ordinal: number, changes: Any = {}) => ({
  op: "execute",
  threadId: THREAD,
  runId: `run-${ordinal}`,
  scopeId: ROOT_SCOPE,
  ...changes,
});
const context = (ordinal: number, changes: Any = {}) => ({ ...execute(ordinal, changes), op: "context" });

const HEAD_A = "a".repeat(40);
const HEAD_B = "b".repeat(40);
const SHOP = "/work/shop";
const NUMSTAT = "12\t3\tsrc/b.ts\0-\t-\tlogo.png\u00000\t4\tsrc/a.ts\0";
const clean = { repository: true, cleanHead: HEAD_A };
const dirty = { repository: true, numstat: NUMSTAT };

const scenarios: Record<string, Any[]> = {
  "a clean folder is noted and snapshotted once the turn is captured": [
    seeded(...settled(1)),
    git({ [SHOP]: clean }),
    now(100),
    baseline(0),
    git({ [SHOP]: { ...dirty, authored: ["src/a.ts", "logo.png"] } }),
    now(151.5),
    context(1),
    execute(1),
    context(1),
    execute(1),
    apply(scopeCreated(rootScope(2)), ...settled(2)),
    now(200),
    baseline(1),
    now(251),
    execute(2),
    context(2),
  ],
  "a dirty folder is snapshotted before the turn": [
    seeded(...settled(1, "interrupted")),
    git({ [SHOP]: { ...dirty, authored: null } }),
    baseline(0),
    baseline(0),
    now(160),
    execute(1),
  ],
  "a late capture materializes the thread's start and its own": [
    seeded(...settled(3, "cancelled")),
    git({ [SHOP]: { ...dirty, authored: "error" } }),
    baseline(2),
    now(360),
    execute(3),
    context(3),
  ],
  "a waiting run settles": [
    seeded(...settled(1, "waiting")),
    git({ [SHOP]: { ...dirty, numstat: "" } }),
    now(160),
    execute(1),
    context(1),
  ],
  "a waiting run that was stopped ends as interrupted": [
    seeded(...settled(1, "waiting"), stopItem(1, "run_interrupt_request", "Stopped by user")),
    git({ [SHOP]: dirty }),
    now(160),
    execute(1),
    context(1),
  ],
  "a stop that a completed run never answered still wins": [
    seeded(
      ...settled(1, "completed", {
        delegatedCompletion: { disposition: "open", nextGeneration: 1, delivery: null },
      }),
      stopItem(1, "run_interrupt_request", ""),
    ),
    git({ [SHOP]: dirty }),
    now(160),
    execute(1),
    context(1),
  ],
  "an answered stop leaves a completed run as it is": [
    seeded(
      ...settled(1),
      stopItem(1, "run_interrupt_request", "Stopped by user"),
      stopItem(1, "run_interrupt_result", "Stopped"),
    ),
    git({ [SHOP]: dirty }),
    now(160),
    execute(1),
  ],
  "a stop is not looked for on an interrupted run": [
    seeded(...settled(1, "interrupted"), stopItem(1, "run_interrupt_request", "Stopped by user")),
    git({ [SHOP]: dirty }),
    execute(1),
  ],
  "a run cancelled while Git captured stays cancelled": [
    seeded(...settled(1, "waiting")),
    git({ [SHOP]: dirty }),
    execute(1, { meanwhile: settled(1, "cancelled") }),
    context(1),
  ],
  "a run that another attempt took over commits nothing": [
    seeded(...settled(1)),
    git({ [SHOP]: dirty }),
    execute(1, { meanwhile: [run(1, "completed", { activeAttemptId: "attempt-retry" })] }),
    execute(1, { meanwhile: [run(1, "running", { activeAttemptId: "attempt-retry" })] }),
    context(1),
  ],
  "targets that cannot be captured": [
    seeded(...settled(1), run(2, "running"), node(2, "running"), run(3, "rolled_back")),
    git({ [SHOP]: dirty }),
    execute(1, { threadId: "thread-unknown" }),
    execute(1, { scopeId: "scope-unknown" }),
    execute(2),
    execute(3),
    execute(4),
    apply(run(5, "completed")),
    execute(5),
    context(5),
    apply(node(1, "completed", { checkpointScopeId: "scope-other" })),
    execute(1),
    context(1, { threadId: "thread-unknown" }),
    context(4),
  ],
  "a side chat never touches Git": [
    apply(
      thread({
        worktreePath: SHOP,
        lineage: {
          parentThreadId: "thread-0",
          relationshipToParent: "fork",
          rootThreadId: "thread-0",
          sideChat: true,
        },
      }),
      providerThread(),
      scopeCreated(rootScope()),
      ...settled(2, "waiting"),
    ),
    folders(tracked("api")),
    git({}),
    context(2),
    execute(2),
    context(2),
  ],
  "a folder without a repository, and one Git cannot read": [
    seeded(...settled(1)),
    git({ [SHOP]: { repository: false } }),
    baseline(0),
    execute(1),
    apply(scopeCreated(rootScope(2)), ...settled(2)),
    git({ [SHOP]: { repository: "error" } }),
    baseline(1),
    execute(2),
  ],
  "captures that fail": [
    seeded(...settled(1)),
    git({ [SHOP]: { ...dirty, capture: "timeout" } }),
    baseline(0),
    execute(1),
    apply(scopeCreated(rootScope(2)), ...settled(2)),
    baseline(1),
    git({ [SHOP]: { ...dirty, capture: "unsupported" } }),
    execute(2),
    baseline(2),
    apply(scopeCreated(rootScope(3)), ...settled(3)),
    git({ [SHOP]: { ...dirty, capture: "exit" } }),
    execute(3),
    baseline(3),
    apply(scopeCreated(rootScope(4)), ...settled(4)),
    git({ [SHOP]: { ...dirty, ref: "error" } }),
    baseline(3),
    execute(4),
    apply(scopeCreated(rootScope(5)), ...settled(5)),
    git({ [SHOP]: { repository: true, cleanHead: "error", numstat: "error" } }),
    baseline(4),
    execute(5),
  ],
  "a clean baseline that cannot be snapshotted": [
    seeded(...settled(1)),
    git({ [SHOP]: { ...clean, captureHead: "exit" } }),
    baseline(0),
    git({ [SHOP]: { ...dirty, captureHead: "exit" } }),
    execute(1),
  ],
  "the repositories of a project": [
    seeded(...settled(1)),
    folders(tracked("api"), tracked("notes", false), tracked("web"), tracked("shop/lib"), tracked("docs")),
    git({
      [SHOP]: { repository: false },
      "/work/api": clean,
      "/work/web": clean,
      "/work/shop/lib": dirty,
      "/work/docs": clean,
    }),
    now(100),
    baseline(0),
    // `api` commits, `web` stays, `lib` has work of before the turn and `docs` a pull.
    git({
      [SHOP]: { repository: false },
      "/work/api": { ...dirty, cleanHead: HEAD_B, authored: ["src/a.ts"] },
      "/work/web": clean,
      "/work/shop/lib": dirty,
      "/work/docs": { ...dirty, cleanHead: HEAD_B, authored: [] },
    }),
    now(160),
    context(1),
    execute(1),
    context(1),
    // The next turn: `api` got another name, `web` was added again and has no baseline.
    apply(scopeCreated(rootScope(2)), ...settled(2)),
    folders({ ...tracked("api"), name: "API" }, tracked("web"), tracked("shop/lib")),
    now(200),
    baseline(1),
    git({
      [SHOP]: dirty,
      "/work/api": { ...dirty, numstat: "error" },
      "/work/web": { ...dirty, capture: "timeout" },
      "/work/shop/lib": { ...dirty, numstat: "" },
    }),
    now(260),
    context(2),
    execute(2),
    context(2),
    // What failed is unknown, so the turn after asks Git again.
    apply(scopeCreated(rootScope(3)), ...settled(3)),
    git({
      [SHOP]: dirty,
      "/work/api": { ...dirty, cleanHead: HEAD_B },
      "/work/web": clean,
      "/work/shop/lib": { ...clean, numstat: NUMSTAT },
    }),
    now(300),
    baseline(2),
    now(360),
    execute(3),
  ],
  "repositories the server knows nothing of": [
    seeded(...settled(2)),
    folders(tracked("api"), tracked("web"), tracked("docs")),
    git({
      [SHOP]: { repository: false },
      "/work/api": clean,
      "/work/web": dirty,
      "/work/docs": { ...dirty, cleanHead: "error", ref: "error" },
    }),
    execute(2),
    context(2),
  ],
  "a repository baseline that fails does not fail the turn": [
    seeded(...settled(1)),
    folders(tracked("api"), tracked("web")),
    git({
      [SHOP]: { ...dirty, capture: "exit" },
      "/work/api": { ...dirty, capture: "exit" },
      "/work/web": { repository: true, cleanHead: "error" },
    }),
    baseline(0),
    git({ [SHOP]: dirty, "/work/api": dirty, "/work/web": dirty }),
    execute(1),
  ],
};

// ---- What runs them ----

let clockNow = START;
const defaultClock = Effect.runSync(Clock.clockWith((clock: Any) => Effect.succeed(clock)));
const clock = Object.create(defaultClock, {
  currentTimeMillisUnsafe: { value: () => clockNow },
  currentTimeMillis: { value: Effect.sync(() => clockNow) },
});

const gitError = (kind: string, cwd: string) =>
  kind === "timeout"
    ? new contracts.VcsProcessTimeoutError({
        operation: "test",
        command: "git",
        cwd,
        timeoutMs: 30_000,
      })
    : kind === "unsupported"
      ? new contracts.VcsUnsupportedOperationError({
          operation: "test",
          kind: "git",
          detail: "The folder is ignored.",
        })
      : new contracts.VcsProcessExitError({
          operation: "test",
          command: "git",
          cwd,
          exitCode: 128,
          detail: "fatal",
        });

const play = (steps: Any[]) => {
  let state: Any = {};
  let threadFolders: Any[] = [];
  let calls: Record<string, string[]> = {};
  let commands: Any[] = [];
  let meanwhile: Any[] = [];
  const refs = new Set<string>();
  const folder = (cwd: string) => {
    if (state[cwd] === undefined) throw new Error(`Git was not scripted in ${cwd}`);
    return state[cwd];
  };
  const answer = (cwd: string, call: string, value: () => Any) =>
    Effect.suspend(() => {
      (calls[cwd] ??= []).push(call);
      const found = value();
      return found === "error" ? Effect.fail(gitError("exit", cwd)) : Effect.succeed(found);
    });
  const write = (cwd: string, call: string, ref: string, failure: () => string | undefined) =>
    Effect.suspend(() => {
      (calls[cwd] ??= []).push(call);
      const kind = failure();
      if (kind !== undefined) return Effect.fail(gitError(kind, cwd));
      refs.add(`${cwd} ${ref}`);
      return Effect.void;
    });
  const list = (paths: ReadonlyArray<string> | undefined) => (paths ?? []).join(",");

  const program = Effect.gen(function* () {
    const projections = yield* ProjectionStore.ProjectionStoreV2;
    const applyAll = (events: Any[]) =>
      Effect.forEach(
        events,
        (one: Any) =>
          projections.apply(Schema.decodeUnknownSync(contracts.OrchestrationV2DomainEventJson)(one)),
        { discard: true },
      ).pipe(Effect.orDie);
    const layerStore = Layer.mock(CheckpointStore.CheckpointStore)({
      isGitRepository: (cwd: string) => answer(cwd, "isGitRepository", () => folder(cwd).repository),
      resolveCleanHead: (cwd: string) =>
        answer(cwd, "resolveCleanHead", () => folder(cwd).cleanHead ?? null),
      hasCheckpointRef: ({ cwd, checkpointRef }: Any) =>
        answer(cwd, `hasCheckpointRef ${checkpointRef}`, () =>
          folder(cwd).ref === "error" ? "error" : refs.has(`${cwd} ${checkpointRef}`),
        ),
      captureCheckpoint: ({ cwd, checkpointRef, previousCheckpointRef, excludePaths }: Any) =>
        Effect.suspend(() => {
          const events = meanwhile;
          meanwhile = [];
          return applyAll(events);
        }).pipe(
          Effect.andThen(
            write(
              cwd,
              `captureCheckpoint ${checkpointRef} after ${previousCheckpointRef ?? null} without [${list(excludePaths)}]`,
              checkpointRef,
              () => folder(cwd).capture,
            ),
          ),
        ),
      captureHeadCheckpoint: ({ cwd, checkpointRef, head, seenAt }: Any) =>
        write(
          cwd,
          `captureHeadCheckpoint ${checkpointRef} of ${head} seen ${seenAt ?? null}`,
          checkpointRef,
          () => folder(cwd).captureHead,
        ),
      diffCheckpoints: (input: Any) => {
        if (input.format !== "numstat" || input.fallbackFromToHead || input.ignoreWhitespace)
          throw new Error("another diff than the summary's");
        return answer(
          input.cwd,
          `numstat ${input.fromCheckpointRef} ${input.toCheckpointRef} without [${list(input.excludePaths)}]`,
          () => folder(input.cwd).numstat ?? "",
        );
      },
      listAuthoredPaths: (input: Any) =>
        answer(
          input.cwd,
          `listAuthoredPaths ${input.fromCheckpointRef} ${input.toCheckpointRef}`,
          () => {
            const { authored } = folder(input.cwd);
            return Array.isArray(authored) ? new Set(authored) : (authored ?? null);
          },
        ),
    });
    const layerFolders = Layer.mock(WorkspaceFolders.WorkspaceFolders)({
      forThread: () => Effect.sync(() => ({ folders: threadFolders, extraRoots: [] })),
      submodules: () => Effect.succeed([]),
    });
    const encodeEvent = Schema.encodeSync(contracts.OrchestrationV2DomainEventJson);
    const layerEvents = Layer.mock(EventSink.EventSinkV2)({
      commitCommand: (input: Any) =>
        Effect.gen(function* () {
          yield* Effect.forEach(input.events, (one: Any) => projections.apply(one));
          commands.push({
            ...input,
            acceptedAt: DateTime.formatIso(input.acceptedAt),
            events: input.events.map((one: Any) => {
              const { id: _, ...event } = encodeEvent(one);
              return event;
            }),
          });
          return { committed: true };
        }).pipe(Effect.orDie),
    });
    const layerCheckpoints = CheckpointService.layer.pipe(
      Layer.provide(
        Layer.mergeAll(
          IdAllocator.layer,
          NodeServices.layer,
          NodeCrypto.layer,
          layerFolders,
          layerStore,
        ),
      ),
    );
    const layerServices = CheckpointCaptureService.layer.pipe(
      Layer.provideMerge(layerCheckpoints),
      Layer.provide(Layer.mergeAll(IdAllocator.layer, layerEvents, ThreadCommandExecutor.layer)),
    );
    return yield* Effect.gen(function* () {
      const checkpoints = yield* CheckpointService.CheckpointServiceV2;
      const captures = yield* CheckpointCaptureService.CheckpointCaptureServiceV2;
      const recorded: Any[] = [];
      for (const step of steps) {
        calls = {};
        commands = [];
        switch (step.op) {
          case "apply":
            yield* applyAll(step.events);
            recorded.push(step);
            break;
          case "git":
            state = step.folders;
            recorded.push(step);
            break;
          case "folders":
            threadFolders = step.folders;
            recorded.push(step);
            break;
          case "now":
            clockNow = Date.parse(step.now);
            recorded.push(step);
            break;
          case "captureBaseline": {
            const result = yield* Effect.result(
              checkpoints.captureBaseline({
                scope: Schema.decodeUnknownSync(contracts.OrchestrationV2CheckpointScopeJson)(
                  step.scope,
                ),
                ordinalWithinScope: step.ordinalWithinScope,
                thread: step.thread,
              }),
            );
            const error =
              result._tag === "Success"
                ? null
                : {
                    _tag: result.failure._tag,
                    scopeId: result.failure.scopeId,
                    ordinalWithinScope: result.failure.ordinalWithinScope,
                    cause: result.failure.cause._tag,
                  };
            recorded.push({ ...step, error, calls });
            break;
          }
          case "execute": {
            const { op: _, meanwhile: events, ...input } = step;
            meanwhile = events ?? [];
            const result = yield* Effect.result(captures.execute(input));
            const error =
              result._tag === "Success"
                ? null
                : {
                    _tag: result.failure._tag,
                    threadId: result.failure.threadId,
                    runId: result.failure.runId,
                    scopeId: result.failure.scopeId,
                    cause: result.failure.cause._tag ?? result.failure.cause.message ?? result.failure.cause,
                  };
            recorded.push({ ...step, error, commands, calls });
            break;
          }
          case "context": {
            const { op: _, threadId, ...input } = step;
            const result = yield* Effect.result(
              projections.getCheckpointCaptureContext(threadId, input),
            );
            recorded.push({
              ...step,
              ...(result._tag === "Success"
                ? { context: encodeContext(result.success) }
                : { error: result.failure._tag }),
            });
            break;
          }
          default:
            throw new Error(`unknown step ${step.op}`);
        }
      }
      return recorded;
    }).pipe(Effect.provide(layerServices));
  });
  const layerDatabase = ProjectionStore.layer.pipe(Layer.provideMerge(Sqlite.layerMemory));
  return Effect.runPromise(
    program.pipe(
      Effect.scoped,
      Effect.provide(layerDatabase),
      Effect.provideService(Clock.Clock, clock),
      Effect.provideService(References.MinimumLogLevel, "None"),
    ),
  );
};

const encodeContext = (found: Any) => {
  const encode = (schema: string, value: Any) =>
    value === undefined || value === null ? null : Schema.encodeSync(contracts[schema])(value);
  return {
    ...found,
    run: encode("OrchestrationV2RunJson", found.run),
    rootNode: encode("OrchestrationV2ExecutionNodeJson", found.rootNode),
    scope: encode("OrchestrationV2CheckpointScopeJson", found.scope),
    providerThread: encode("OrchestrationV2ProviderThreadJson", found.providerThread),
    preservedCheckpointOrdinals: [...found.preservedCheckpointOrdinals].toSorted(
      (left: number, right: number) => left - right,
    ),
    repositoryScopes: found.repositoryScopes.map((scope: Any) =>
      encode("OrchestrationV2CheckpointScopeJson", scope),
    ),
    repositoryScopesWithBaseline: [...found.repositoryScopesWithBaseline].toSorted(),
  };
};

const lines: string[] = [];
for (const [name, steps] of Object.entries(scenarios)) {
  clockNow = START;
  lines.push(JSON.stringify({ name, steps: await play(steps) }));
}
fs.writeFileSync(path.join(here, "node.jsonl"), `${lines.join("\n")}\n`);
console.log(`${lines.length} scenarios`);
