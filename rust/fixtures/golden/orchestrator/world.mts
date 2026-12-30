// Node's real orchestrator on a fresh in-memory database, with a clock that stands still, ids that
// count, and providers and sessions that only answer questions.
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

type Any = any;
const root = NodePath.resolve(
  NodePath.dirname(NodeURL.fileURLToPath(import.meta.url)),
  "../../../..",
);
const fromRoot = (file: string) => import(NodeURL.pathToFileURL(NodePath.join(root, file)).href);
const effect = (module: string) => fromRoot(`apps/server/node_modules/effect/dist/${module}.js`);
const server = (module: string) => fromRoot(`apps/server/src/${module}.ts`);
const v2 = (module: string) => server(`orchestration-v2/${module}`);
const core = (module: string) => fromRoot(`packages/provider-core/src/server/${module}.ts`);

export const Cause = await effect("Cause");
const Clock = await effect("Clock");
export const DateTime = await effect("DateTime");
export const Effect = await effect("Effect");
export const Exit = await effect("Exit");
const Layer = await effect("Layer");
const Logger = await effect("Logger");
export const Option = await effect("Option");
const References = await effect("References");
const Scheduler = await effect("Scheduler");
export const Schema = await effect("Schema");
export const SqlClient = await fromRoot("apps/server/node_modules/effect/dist/sql/SqlClient.js");
const NodeCrypto = await fromRoot(
  "apps/server/node_modules/@effect/platform-node/dist/NodeCrypto.js",
);
const NodeServices = await fromRoot(
  "apps/server/node_modules/@effect/platform-node/dist/NodeServices.js",
);
export const contracts = await fromRoot("packages/contracts/src/index.ts");

const Sqlite = await server("persistence/Sqlite");
const ServerSettings = await server("serverSettings");
const ManagedPolicy = await server("policy/ManagedPolicy");
const ProviderInstanceRegistry = await server("provider/ProviderInstanceRegistry");
const TaskFolderStore = await server("workspace/TaskFolderStore");
const WorkspaceFolders = await server("workspace/WorkspaceFolders");
const CheckpointStore = await server("checkpointing/CheckpointStore");
const CheckpointService = await v2("CheckpointService");
const CommandPolicy = await v2("CommandPolicy");
const CommandReceiptStore = await v2("CommandReceiptStore");
const ContextHandoffService = await v2("ContextHandoffService");
export const DispatchModeLimit = await v2("DispatchModeLimit");
export const EffectOutbox = await v2("EffectOutbox");
export const EventSink = await v2("EventSink");
const EventStore = await v2("EventStore");
export const Orchestrator = await v2("Orchestrator");
const ProjectStore = await v2("ProjectStore");
export const ProjectionStore = await v2("ProjectionStore");
const ProviderAdapterRegistry = await v2("ProviderAdapterRegistry");
const ProviderSessionManager = await v2("ProviderSessionManager");
export const ProviderRuntimeRecoveryService = await v2("ProviderRuntimeRecoveryService");
const ProviderSwitchService = await v2("ProviderSwitchService");
const RuntimePolicy = await v2("RuntimePolicy");
const ThreadForkService = await v2("ThreadForkService");
const ThreadViewers = await v2("ThreadViewers");
const TurnItemPositionStore = await v2("TurnItemPositionStore");
const IdAllocator = await core("IdAllocator");
const ProviderContinuationRequests = await core("ProviderContinuationRequests");
const { ClaudeProviderCapabilitiesV2 } = await v2("Adapters/ClaudeAdapterV2");
const { CodexProviderCapabilitiesV2 } = await v2("Adapters/CodexAdapterV2");

export const START = Date.parse("2026-05-01T00:00:00.000Z");

/** What a provider instance answers. The Rust side builds the same ones from the fixture. */
export const providers: ReadonlyArray<Any> = [
  {
    instanceId: "codex",
    driver: "codex",
    capabilities: CodexProviderCapabilitiesV2,
  },
  {
    instanceId: "codex_alternate",
    driver: "codex",
    capabilities: CodexProviderCapabilitiesV2,
  },
  {
    instanceId: "claude",
    driver: "claudeAgent",
    capabilities: ClaudeProviderCapabilitiesV2,
  },
  {
    instanceId: "antigravity",
    driver: "antigravity",
    capabilities: {
      ...CodexProviderCapabilitiesV2,
      turns: { ...CodexProviderCapabilitiesV2.turns, supportsNativeGoals: true },
    },
  },
];

/** `planSelectionTransition` of every provider: a model named `restart-*` needs a new session. */
const selectionTransition = (target: Any) => ({
  type: String(target.model).startsWith("restart-") ? "restart_session" : "apply_on_next_turn",
});

const adapters = providers.map((provider) => ({
  instanceId: provider.instanceId,
  driver: provider.driver,
  getCapabilities: () => Effect.succeed(provider.capabilities),
  planSelectionTransition: ({ target }: Any) => Effect.succeed(selectionTransition(target)),
  openSession: () => Effect.die("no provider runs here"),
}));

/**
 * `IdAllocator.layer` with a count in place of the random part. The count is per id without it, so
 * the ids of one command do not depend on what other threads did meanwhile.
 */
const layerCountedIds = () => {
  const counts = new Map<string, number>();
  const counted = (allocated: Any) =>
    Effect.map(allocated, (id: string) => {
      const prefix = id.slice(0, id.lastIndexOf(":"));
      const count = (counts.get(prefix) ?? 0) + 1;
      counts.set(prefix, count);
      return `${prefix}:${count}`;
    });
  return Layer.effect(
    IdAllocator.IdAllocatorV2,
    Effect.map(IdAllocator.IdAllocatorV2, ({ allocate, derive }: Any) =>
      IdAllocator.IdAllocatorV2.of({
        derive,
        allocate: Object.fromEntries(
          Object.entries(allocate).map(([kind, allocateId]: Any) => [
            kind,
            // These two have no random part.
            kind === "checkpointScope" || kind === "checkpoint"
              ? allocateId
              : (input: Any) => counted(allocateId(input)),
          ]),
        ),
      }),
    ),
  ).pipe(Layer.provide(IdAllocator.layer));
};

/** Counts the fibers' queued work, so a caller can wait until nothing is left to run. */
const makeIdleTracker = () => {
  let queued = 0;
  const scheduler = new Scheduler.MixedScheduler("async", (run: () => void) => {
    queued += 1;
    let done = false;
    const settle = () => {
      if (!done) queued -= 1;
      done = true;
    };
    const timer = setImmediate(() => {
      settle();
      run();
    });
    return () => {
      settle();
      clearImmediate(timer);
    };
  });
  const turn = () => new Promise<void>((resolve) => setImmediate(resolve));
  // SQLite answers in place here, so file reads are the only work a fiber can wait for unseen.
  const reading = () =>
    process.getActiveResourcesInfo().some((resource) => resource.startsWith("FSReq"));
  const idle = async () => {
    for (let quiet = 0; quiet < 2;) {
      await turn();
      quiet = queued === 0 && !reading() ? quiet + 1 : 0;
    }
  };
  return { scheduler, idle: Effect.promise(idle) };
};

export interface WorldOptions {
  /** Server settings that differ from the defaults. */
  readonly settings?: Any;
  /** `limits.maxRuntimeMode` of an administrator's policy. */
  readonly maxRuntimeMode?: string;
}

export const makeWorld = (options: WorldOptions) => {
  let now = START;
  const defaultClock = Effect.runSync(Clock.clockWith((clock: Any) => Effect.succeed(clock)));
  const clock = Object.create(defaultClock, {
    currentTimeMillisUnsafe: { value: () => now },
    currentTimeMillis: { value: Effect.sync(() => now) },
    sleep: { value: () => Effect.die(new Error("a recorded sequence must not wait")) },
  });
  const sessions = new Map<string, Any>();
  const continuations: Array<Any> = [];
  const warnings: Array<string> = [];
  const tracker = makeIdleTracker();

  const session = (state: Any) => ({
    providerSession: {
      capabilities: {
        ...providers.find(({ instanceId }) => instanceId === state.instanceId)!.capabilities,
      },
    },
    ...(state.appliesModelSelection === true ? { applyModelSelection: () => Effect.void } : {}),
    ...(state.backgroundWork === undefined
      ? {}
      : {
          hasPendingBackgroundWork: Effect.sync(() => state.backgroundWork.length > 0),
          hasPendingBackgroundWorkForThread: (thread: Any) =>
            Effect.sync(() => state.backgroundWork.includes(thread.id)),
        }),
  });
  const layerSessions = Layer.mock(ProviderSessionManager.ProviderSessionManagerV2)({
    get: (id: string) => {
      const state = sessions.get(id);
      return Effect.succeed(state === undefined ? Option.none() : Option.some(session(state)));
    },
  });

  const layerDatabase = Sqlite.layerMemory;
  const layerPolicy = Layer.unwrap(
    Effect.map(
      ManagedPolicy.fromDocument(
        "/test/policy.json",
        options.maxRuntimeMode === undefined
          ? undefined
          : { organization: "Acme", limits: { maxRuntimeMode: options.maxRuntimeMode } },
      ),
      ({ summary }: Any) => ServerSettings.layerTest(options.settings ?? {}, summary),
    ),
  );
  const layerStores = Layer.mergeAll(
    CommandReceiptStore.layer,
    EffectOutbox.layer,
    EventStore.layer,
    ProjectStore.layer,
    ProjectionStore.layer,
    TaskFolderStore.layer,
    ThreadViewers.layer,
    TurnItemPositionStore.layer,
  ).pipe(Layer.provideMerge(layerDatabase));
  const layerIds = layerCountedIds();
  const layerRegistry = ProviderAdapterRegistry.layerFromAdapters(adapters);
  const layerRuntimePolicy = RuntimePolicy.layerFromProjectStore.pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(ProviderInstanceRegistry.ProviderInstanceRegistry)({
          getInstance: () => Effect.undefined,
        }),
        Layer.mock(WorkspaceFolders.WorkspaceFolders)({
          forThread: () => Effect.succeed({ folders: [] }),
        }),
      ),
    ),
  );
  const layerCheckpoints = CheckpointService.layer.pipe(
    Layer.provide(
      Layer.mergeAll(
        Layer.mock(CheckpointStore.CheckpointStore)({}),
        Layer.mock(WorkspaceFolders.WorkspaceFolders)({}),
      ),
    ),
  );
  const layerContinuations = Layer.succeed(
    ProviderContinuationRequests.ProviderContinuationRequests,
    {
      offer: (request: Any) =>
        Effect.sync(() => {
          continuations.push(request);
        }),
      take: Effect.never,
    },
  );
  const layer = Layer.merge(Orchestrator.layer, ProviderRuntimeRecoveryService.layer).pipe(
    Layer.provide(
      Layer.mergeAll(
        layerCheckpoints,
        CommandPolicy.layer,
        ContextHandoffService.layer,
        layerContinuations,
        layerRuntimePolicy,
        layerSessions,
        ProviderSwitchService.layer,
        ThreadForkService.layer,
      ),
    ),
    Layer.provideMerge(EventSink.layerFromStores),
    Layer.provideMerge(layerStores),
    Layer.provide(Layer.mergeAll(layerIds, layerRegistry, layerPolicy)),
    Layer.provide(Layer.mergeAll(NodeServices.layer, NodeCrypto.layer)),
  );

  const logger = Logger.make(({ message, logLevel, cause }: Any) => {
    if (logLevel === "Warn" || logLevel === "Error" || logLevel === "Fatal")
      warnings.push([message].flat().map(String).join(" ") + ` ${Cause.pretty(cause)}`);
  });
  const run = (program: Any) =>
    Effect.runPromise(
      program.pipe(
        Effect.provide(layer),
        Effect.provide(Logger.layer([logger])),
        Effect.provideService(Clock.Clock, clock),
        Effect.provideService(Scheduler.Scheduler, tracker.scheduler),
        Effect.provideService(References.MinimumLogLevel, "Warn"),
        Effect.scoped,
      ),
    );
  return {
    run,
    idle: tracker.idle,
    sessions,
    continuations,
    warnings,
    now: () => now,
    advance: (millis: number) => {
      now += millis;
    },
  };
};
