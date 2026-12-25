import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import {
  EnvironmentId,
  type OrchestrationV2ProviderSession,
  type OrchestrationV2ProviderThread,
  ProviderDriverKind,
  ProviderInstanceId,
  ProviderSessionId,
  ProviderThreadId,
  ThreadId,
} from "@ortres/contracts";
import { AcpProviderCapabilitiesV2 } from "@ortres/provider-acp/server/adapter";
import { AcpRegistrySessionHost } from "@ortres/provider-acp-registry/server";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import * as McpProviderSessions from "@ortres/provider-core/server/McpProviderSessions";
import * as ProviderAdapter from "@ortres/provider-core/server/ProviderAdapter";
import * as ProviderContinuationRequests from "@ortres/provider-core/server/ProviderContinuationRequests";
import * as ProviderEventLoggers from "@ortres/provider-core/server/ProviderEventLoggers";
import * as TestProviderHost from "@ortres/provider-testing/TestProviderHost";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";
import * as TestClock from "effect/testing/TestClock";
import { HttpRouter, HttpServer, HttpServerRequest, HttpServerResponse } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import { makeTurnInput } from "../orchestration-v2/Adapters/AcpAdapterV2.testkit.ts";
import * as SqlitePersistence from "../persistence/Sqlite.ts";
import * as OrtresdAcpSessions from "./OrtresdAcpSessions.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";

const SECRET = "sidecar-secret";
const settings = Schema.decodeSync(AcpRegistrySettings)({ source: "local", commandPath: "agent" });
const TOKEN = "Bearer thread-token";
const driver = ProviderDriverKind.make("acpRegistry");
const instanceId = ProviderInstanceId.make("acp-agent");
const threadId = ThreadId.make("thread-1");
const providerSessionId = ProviderSessionId.make("provider-session-1");
const at = DateTime.makeUnsafe("2026-12-24T10:00:00.000Z");
const modelSelection = { instanceId, model: "default" } as const;
const runtimePolicy = {
  runtimeMode: "approval-required",
  interactionMode: "default",
  cwd: "/repo",
} as const;

const providerSession: OrchestrationV2ProviderSession = {
  id: providerSessionId,
  driver,
  providerInstanceId: instanceId,
  status: "ready",
  cwd: "/repo",
  model: null,
  capabilities: AcpProviderCapabilitiesV2,
  extensionStatuses: [],
  createdAt: at,
  updatedAt: at,
  lastError: null,
};
const providerThread: OrchestrationV2ProviderThread = {
  id: ProviderThreadId.make("provider-thread-1"),
  driver,
  providerInstanceId: instanceId,
  providerSessionId,
  appThreadId: threadId,
  ownerNodeId: null,
  nativeThreadRef: null,
  nativeConversationHeadRef: null,
  status: "idle",
  firstRunOrdinal: null,
  lastRunOrdinal: null,
  handoffIds: [],
  forkedFrom: null,
  pendingBackgroundTasks: [],
  contextUsage: null,
  nativeMetadata: null,
  goal: null,
  createdAt: at,
  updatedAt: at,
};
const openedSession = {
  providerSession,
  canResumeAfterRestart: true,
  sharedProcessKey: null,
  backgroundTasksEndWithProcess: null,
  hasPendingBackgroundWork: true,
  awaitsBackgroundTasks: false,
};
const mcpConfig = {
  environmentId: EnvironmentId.make("environment-1"),
  threadId,
  providerSessionId: "mcp-credential-1",
  providerInstanceId: instanceId,
  endpoint: "http://127.0.0.1:1/mcp",
  authorizationHeader: TOKEN,
  browserToolsAvailable: false,
  capabilities: new Set(["tasks"]),
  hasPendingWake: Effect.succeed(false),
};
const openInput: ProviderAdapter.ProviderAdapterV2OpenSessionInput = {
  threadId,
  providerSessionId,
  modelSelection,
  runtimePolicy,
  promptSuggestions: Effect.succeed(true),
};

/** ortresd's internal socket. Each call is recorded; `handlers` answer instead of the defaults. */
const fakeOrtresd = Effect.fn("fakeOrtresd")(function* (handlers: Record<string, unknown> = {}) {
  const calls: Array<{ readonly method: string; readonly payload: any }> = [];
  const messages = yield* Queue.unbounded<OrtresdInternal.AcpRegistryMessage>();
  const events = yield* Queue.unbounded<ProviderAdapter.ProviderAdapterV2Event>();
  let sockets = 0;
  const waiting: Array<{
    readonly method: string;
    readonly count: number;
    readonly reached: Deferred.Deferred<void>;
  }> = [];
  const known: Record<string, unknown> = {
    connect: () =>
      Stream.concat(Stream.make({ _tag: "Connected" as const }), Stream.fromQueue(messages)),
    events: () => Stream.fromQueue(events),
    openSession: () => Effect.succeed(openedSession),
    readSession: () => Effect.succeed(openedSession),
    closeSession: () => Effect.succeed(true),
    ensureThread: () => Effect.succeed(providerThread),
    hasPendingBackgroundWork: () => Effect.succeed(false),
    toolResultEpoch: () => Effect.succeed(7),
    acceptUrlAuthentication: () => Effect.succeed(true),
    ...Object.fromEntries(
      [
        "resolved",
        "continuationDispatched",
        "clearContinuation",
        "continuationRunEndedWithoutStarting",
        "releaseContinuation",
        "setMcpSession",
        "clearMcpSession",
        "recordHtmlRender",
        "takeHtmlRender",
        "recordToolResult",
        "startTurn",
        "signInStop",
      ].map((method) => [method, () => Effect.succeed(null)]),
    ),
    ...handlers,
  };
  const recorded = Object.fromEntries(
    Object.entries(known).map(([method, answer]) => [
      `internal.acpRegistry.${method}`,
      (payload: unknown) => {
        calls.push({ method, payload });
        const count = calls.filter((call) => call.method === method).length;
        for (const wait of waiting) {
          if (wait.method === method && wait.count === count) {
            Deferred.doneUnsafe(wait.reached, Effect.void);
          }
        }
        return (answer as (payload: unknown) => unknown)(payload);
      },
    ]),
  );
  const layerHandlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
    ...OrtresdInternalTestkit.tableDeferrals,
    ...OrtresdInternalTestkit.vcsDeferrals,
    ...recorded,
  });
  const scope = yield* Scope.fork(yield* Effect.scope);
  const services = yield* Layer.build(
    HttpRouter.serve(
      HttpRouter.add(
        "GET",
        "/internal",
        Effect.gen(function* () {
          const request = yield* HttpServerRequest.HttpServerRequest;
          if (request.headers["x-ortres-sidecar"] !== SECRET) {
            return HttpServerResponse.empty({ status: 401 });
          }
          sockets += 1;
          return yield* yield* RpcServer.toHttpEffectWebsocket(OrtresdInternal.OrtresdInternalRpcs);
        }).pipe(Effect.provide(Layer.mergeAll(layerHandlers, RpcSerialization.layerJson))),
      ),
      { disableListenLog: true },
    ).pipe(Layer.provideMerge(NodeHttpServer.layerTest)),
  ).pipe(Scope.provide(scope));
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return {
    url: `${origin.replace(/^http/, "ws")}/internal`,
    calls,
    called: (method: string) => calls.filter((call) => call.method === method),
    /** The `count`th call of `method`. */
    received: (method: string, count = 1) =>
      Effect.suspend(() => {
        if (calls.filter((call) => call.method === method).length >= count) return Effect.void;
        const reached = Deferred.makeUnsafe<void>();
        waiting.push({ method, count, reached });
        return Deferred.await(reached);
      }),
    messages,
    events,
    sockets: () => sockets,
    kill: Scope.close(scope, Exit.void),
  };
});

const collectWarnings = () => {
  const warnings: Array<string> = [];
  const logger = Logger.make(({ logLevel, message }) => {
    if (logLevel === "Warn") warnings.push(JSON.stringify(message));
  });
  return { warnings, layer: Logger.layer([logger], { mergeWithExisting: false }) };
};

interface Agents {
  readonly resolve?: AcpRegistrySupport.AcpRegistryCatalog["Service"]["resolve"];
  readonly nativeEvents?: Array<unknown>;
}

const layerAgents = (agents: Agents) =>
  Layer.mergeAll(
    Layer.mock(AcpRegistrySupport.AcpRegistryCatalog, {
      resolve: agents.resolve ?? (() => Effect.die("not resolved here")),
    }),
    Layer.succeed(ProviderEventLoggers.ProviderEventLoggers, {
      canonical: undefined,
      native:
        agents.nativeEvents === undefined
          ? undefined
          : {
              filePath: "",
              write: (event) => Effect.sync(() => void agents.nativeEvents!.push(event)),
              close: () => Effect.void,
            },
    }),
    TestProviderHost.layer(),
  ).pipe(Layer.provide(NodeServices.layer));

/** The adapter an ACP instance gets, over one whose own sessions only count their opens. */
const adapterOf = Effect.fn("adapterOf")(function* (
  services: Context.Context<AcpRegistrySessionHost>,
  agents: Agents = {},
) {
  const opened: Array<ProviderAdapter.ProviderAdapterV2OpenSessionInput> = [];
  const inNode = { providerSessionId, driver } as ProviderAdapter.ProviderAdapterV2SessionRuntime;
  const adapter = ProviderAdapter.ProviderAdapterV2.of({
    instanceId,
    driver,
    getCapabilities: () => Effect.succeed(AcpProviderCapabilitiesV2),
    planSelectionTransition: () => Effect.succeed({ type: "apply_on_next_turn" }),
    openSession: (input) =>
      Effect.sync(() => {
        opened.push(input);
        return inNode;
      }),
  });
  const hosted = yield* Context.get(services, AcpRegistrySessionHost)
    .host({
      adapter,
      instance: {
        instanceId,
        displayName: "Agent",
        environment: [{ name: "AGENT_KEY", value: "from-instance", sensitive: true }],
        enabled: true,
        config: settings,
      },
      hostEnvironment: { PATH: "/shell/bin", ORTRES_SIDECAR_SECRET: SECRET, UNSET: undefined },
      selfInvocation: { command: "node", entrypoint: "/server/bin.ts" },
      startupKey: "local:acp-agent",
    })
    .pipe(Effect.provide(layerAgents(agents)));
  return { adapter: hosted, opened, inNode };
});

/** One sign-in from Settings, whose flow is `flow-1`. */
const hostedSignIn = Effect.fn("hostedSignIn")(function* (
  services: Context.Context<AcpRegistrySessionHost>,
  agents: Agents = {},
) {
  const signIn = yield* Context.get(services, AcpRegistrySessionHost).signIn!({
    instanceId,
    settings,
    environment: { PATH: "/shell/bin", ORTRES_SIDECAR_SECRET: SECRET },
    selfInvocation: { command: "node", entrypoint: "/server/bin.ts" },
  }).pipe(Effect.provide(layerAgents(agents)));
  return signIn("agent-login", {
    flowId: "flow-1",
    expiresAt: 0,
    setInteraction: () => Effect.void,
    verifying: Effect.void,
  });
});

const connectTo = (url: string) =>
  Layer.build(
    OrtresdAcpSessions.layer.pipe(
      Layer.provide([
        OrtresdInternal.layer({ url, secret: Redacted.make(SECRET) }),
        SqlitePersistence.layerMemory,
      ]),
    ),
  ).pipe(
    // Beside the store: the public type names only what is always there.
    Effect.map(
      (services) =>
        services as Context.Context<
          McpProviderSessions.McpProviderSessions | AcpRegistrySessionHost
        >,
    ),
  );

/** The sign-in action the coordinator shows next: one, or none once it is withdrawn. */
const signIn = Effect.fn("signIn")(function* (shown: boolean) {
  const coordinator = yield* AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator;
  const reached = yield* Deferred.make<void>();
  yield* coordinator
    .watchUrlAuthAction(instanceId, (action) =>
      (action !== null) === shown ? Deferred.succeed(reached, undefined) : Effect.void,
    )
    .pipe(Effect.raceFirst(Deferred.await(reached)));
});

const buildFromEnvironment = (environment: Record<string, string>) =>
  Layer.build(
    OrtresdAcpSessions.layerMcpProviderSessions.pipe(
      Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-acp-" })),
      Layer.provide(NodeServices.layer),
      Layer.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment }))),
    ),
  );

const hostOf = (services: Context.Context<McpProviderSessions.McpProviderSessions>) =>
  Context.getOption(
    services as Context.Context<McpProviderSessions.McpProviderSessions | AcpRegistrySessionHost>,
    AcpRegistrySessionHost,
  );

describe("ORTRES_RUST_ACP", () => {
  it.live("does nothing when it is not set", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd();
      const log = collectWarnings();
      const services = yield* buildFromEnvironment({
        ORTRES_ORTRESD_URL: ortresd.url,
        ORTRES_SIDECAR_SECRET: SECRET,
      }).pipe(Effect.provide(log.layer));
      const store = Context.get(services, McpProviderSessions.McpProviderSessions);
      yield* store.set(mcpConfig);
      yield* store.recordToolResult(threadId, "delegate_task", { a: 1 }, { ok: true });
      assert.strictEqual(yield* store.toolResultEpoch(threadId), 1);
      assert.deepStrictEqual(yield* store.takeToolResult(threadId, "delegate_task", { a: 1 }), {
        ok: true,
      });
      assert.isTrue(Option.isNone(hostOf(services)));
      assert.strictEqual(ortresd.sockets(), 0);
      assert.deepStrictEqual(log.warnings, []);
    }).pipe(Effect.scoped),
  );

  it.live("warns once and stays in this server when ortresd did not start it", () =>
    Effect.gen(function* () {
      const log = collectWarnings();
      const services = yield* buildFromEnvironment({ ORTRES_RUST_ACP: "1" }).pipe(
        Effect.provide(log.layer),
      );
      assert.isTrue(Option.isNone(hostOf(services)));
      assert.strictEqual(log.warnings.length, 1);
      assert.include(log.warnings[0], "ORTRES_RUST_ACP needs ortresd");
    }).pipe(Effect.scoped),
  );

  it.live("adds the session host behind ortresd", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd();
      const services = yield* buildFromEnvironment({
        ORTRES_RUST_ACP: "1",
        ORTRES_ORTRESD_URL: ortresd.url,
        ORTRES_SIDECAR_SECRET: SECRET,
      });
      assert.isTrue(Option.isSome(hostOf(services)));
      // The connection for agents opens with the first session.
      assert.deepStrictEqual(ortresd.calls, []);
    }).pipe(Effect.scoped),
  );
});

describe("OrtresdAcpSessions", () => {
  it.live("opens sessions in this server, with one warning, when ortresd is too old", () => {
    const log = collectWarnings();
    return Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd({ connect: () => Stream.die("Unknown request tag") });
      const { adapter, opened, inNode } = yield* adapterOf(yield* connectTo(ortresd.url));
      assert.strictEqual(yield* adapter.openSession(openInput), inNode);
      assert.strictEqual(yield* adapter.openSession(openInput), inNode);
      assert.strictEqual(opened.length, 2);
      assert.strictEqual(opened[0], openInput);
      assert.deepStrictEqual(ortresd.called("openSession"), []);
      assert.strictEqual(ortresd.called("connect").length, 1);
      assert.strictEqual(log.warnings.length, 1);
      assert.include(log.warnings[0], "ortresd cannot run ACP agents");
    }).pipe(Effect.provide(log.layer), Effect.scoped);
  });

  it.effect("opens sessions in this server when ortresd does not answer", () => {
    const log = collectWarnings();
    return Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd({ connect: () => Stream.never });
      const { adapter, inNode } = yield* adapterOf(yield* connectTo(ortresd.url));
      const opening = yield* adapter.openSession(openInput).pipe(Effect.forkScoped);
      yield* ortresd.received("connect");
      yield* TestClock.adjust("10 seconds");
      assert.strictEqual(yield* Fiber.join(opening), inNode);
      assert.strictEqual(
        log.warnings.filter((warning) => warning.includes("did not answer in time")).length,
        1,
      );
    }).pipe(Effect.provide(log.layer), Effect.scoped);
  });

  it.live("opens, drives and closes a session in ortresd", () =>
    Effect.gen(function* () {
      const refused = new ProviderAdapter.ProviderAdapterProtocolError({
        driver,
        detail: "The agent refused",
      });
      const ortresd = yield* fakeOrtresd({ steerTurn: () => Effect.fail(refused) });
      const services = yield* connectTo(ortresd.url);
      const store = Context.get(services, McpProviderSessions.McpProviderSessions);
      yield* store.set(mcpConfig);
      assert.deepStrictEqual(ortresd.called("setMcpSession"), []);

      const { adapter, opened } = yield* adapterOf(services);
      const scope = yield* Scope.make();
      const session = yield* adapter.openSession(openInput).pipe(Scope.provide(scope));
      assert.deepStrictEqual(opened, []);
      assert.deepStrictEqual(
        ortresd.calls.map(({ method }) => method),
        ["connect", "setMcpSession", "openSession"],
      );
      const [connect, setMcp, open] = ortresd.calls.map(({ payload }) => payload);
      assert.deepStrictEqual(connect.selfInvocation, {
        command: "node",
        entrypoint: "/server/bin.ts",
      });
      assert.isFalse(connect.nativeEvents);
      assert.deepStrictEqual(setMcp.capabilities, ["tasks"]);
      assert.strictEqual(setMcp.authorizationHeader, TOKEN);
      assert.notProperty(setMcp, "hasPendingWake");
      assert.deepStrictEqual(open.input, {
        threadId,
        providerSessionId,
        modelSelection,
        runtimePolicy,
      });
      assert.deepStrictEqual(open.instance.environment, [
        { name: "PATH", value: "/shell/bin", sensitive: true },
        { name: "AGENT_KEY", value: "from-instance", sensitive: true },
      ]);

      assert.isTrue(session.canResumeAfterRestart);
      assert.isUndefined(session.sharedProcessKey);
      assert.isUndefined(session.awaitBackgroundTasks);
      assert.isUndefined(session.resumeTurn);
      assert.isFalse(yield* session.hasPendingBackgroundWork!);
      assert.deepStrictEqual(session.providerSession, providerSession);

      const running = { ...providerSession, status: "running" as const };
      yield* Queue.offer(ortresd.events, {
        type: "provider_session.updated",
        driver,
        providerSession: running,
      });
      const events = yield* session.events.pipe(Stream.take(1), Stream.runCollect);
      assert.deepStrictEqual(Array.from(events), [
        { type: "provider_session.updated", driver, providerSession: running },
      ]);
      assert.strictEqual(session.providerSession.status, "running");

      const thread = yield* session.ensureThread({ threadId, modelSelection, runtimePolicy });
      assert.deepStrictEqual(thread, providerThread);
      const turn = makeTurnInput({
        threadId,
        providerThread: thread,
        instanceId,
        runtimePolicy,
        now: at,
        messageText: "half \ud83d",
      });
      yield* session.startTurn(turn);
      const started = ortresd.called("startTurn")[0]!.payload;
      assert.strictEqual(started.providerSessionId, providerSessionId);
      assert.strictEqual(started.input.message.text, "half \ufffd");
      assert.strictEqual(started.input.providerThread.createdAt, "2026-12-24T10:00:00.000Z");

      const steered = yield* session
        .steerTurn({ ...turn, providerTurnId: "turn-1" as never })
        .pipe(Effect.flip);
      assert.strictEqual(steered._tag, "ProviderAdapterProtocolError");
      assert.strictEqual(steered.message, refused.message);

      yield* Scope.close(scope, Exit.void);
      assert.deepStrictEqual(ortresd.called("closeSession")[0]!.payload, { providerSessionId });
      assert.deepStrictEqual(ortresd.called("clearMcpSession")[0]!.payload, { threadId });
    }).pipe(Effect.scoped),
  );

  it.live("reports a failed open and does not try it again in this server", () =>
    Effect.gen(function* () {
      const failure = new ProviderAdapter.ProviderAdapterOpenSessionError({
        driver,
        providerSessionId,
        requiresSignIn: true,
      });
      const ortresd = yield* fakeOrtresd({ openSession: () => Effect.fail(failure) });
      const { adapter, opened } = yield* adapterOf(yield* connectTo(ortresd.url));
      const error = yield* adapter.openSession(openInput).pipe(Effect.scoped, Effect.flip);
      assert.strictEqual(error._tag, "ProviderAdapterOpenSessionError");
      assert.propertyVal(error, "requiresSignIn", true);
      assert.deepStrictEqual(opened, []);
      assert.strictEqual(ortresd.called("closeSession").length, 1);
    }).pipe(Effect.scoped),
  );

  it.effect("fails a turn whose ortresd died and opens the next session here", () => {
    const log = collectWarnings();
    return Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd({ startTurn: () => Effect.never });
      const { adapter, opened, inNode } = yield* adapterOf(yield* connectTo(ortresd.url));
      const session = yield* adapter.openSession(openInput);
      const reading = yield* session.events.pipe(Stream.runDrain, Effect.flip, Effect.forkScoped);
      const starting = yield* session
        .startTurn(makeTurnInput({ threadId, providerThread, instanceId, runtimePolicy, now: at }))
        .pipe(Effect.flip, Effect.forkScoped);
      yield* Effect.all([ortresd.received("startTurn"), ortresd.received("events")]);
      yield* ortresd.kill;
      assert.strictEqual((yield* Fiber.join(starting))._tag, "ProviderAdapterTurnStartError");
      assert.strictEqual((yield* Fiber.join(reading))._tag, "ProviderAdapterEventStreamError");
      assert.isFalse(yield* session.hasPendingBackgroundWork!);
      assert.deepStrictEqual(opened, []);

      yield* TestClock.adjust("4 seconds");
      const next = yield* adapter.openSession(openInput).pipe(Effect.forkScoped);
      yield* TestClock.adjust("999 millis");
      assert.deepStrictEqual(opened, []);
      yield* TestClock.adjust("1 millis");
      assert.strictEqual(yield* Fiber.join(next), inNode);
      assert.strictEqual(opened.length, 1);
      assert.strictEqual(
        log.warnings.filter((warning) => warning.includes("ACP agents ended")).length,
        1,
      );
    }).pipe(Effect.provide(log.layer), Effect.scoped);
  });

  it.live("answers what ortresd asks", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd();
      const nativeEvents: Array<unknown> = [];
      const coordinator = yield* AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator;
      let released = false;
      const { adapter } = yield* adapterOf(yield* connectTo(ortresd.url), {
        nativeEvents,
        resolve: (settings, cwd, environment) =>
          settings.commandPath === "missing"
            ? Effect.fail(
                new AcpRegistrySupport.AcpRegistryError({
                  reason: "runner_unavailable",
                  detail: "Not on PATH.",
                }),
              )
            : Effect.acquireRelease(
                Effect.succeed({
                  distribution: "local" as const,
                  spawn: { command: "/agent", args: [], cwd, env: { ...environment } },
                }),
                () => Effect.sync(() => void (released = true)),
              ),
      });
      const scope = yield* Scope.make();
      yield* adapter.openSession(openInput).pipe(Scope.provide(scope));
      assert.isTrue(ortresd.called("connect")[0]!.payload.nativeEvents);

      const commands = { slashCommands: [], skills: [] };
      const configuration = { models: [], currentModelId: null, configOptions: [] };
      const environment = { PATH: "/shell/bin" };
      yield* Queue.offerAll(ortresd.messages, [
        { _tag: "Resolve", id: 1, settings, cwd: "/repo", environment },
        {
          _tag: "Resolve",
          id: 2,
          settings: { ...settings, commandPath: "missing" },
          cwd: "/repo",
          environment,
        },
        { _tag: "NativeEvent", event: { method: "session/update" }, threadId },
        { _tag: "AvailableCommands", instanceId, commands },
        { _tag: "LiveConfiguration", instanceId, configuration },
        {
          _tag: "UrlAuthAction",
          instanceId,
          action: { elicitationId: "sign-in-1", url: "https://example.com/", message: "Sign in" },
        },
      ]);
      yield* ortresd.received("resolved", 2);
      const resolved = ortresd.called("resolved").map(({ payload }) => payload);
      assert.deepStrictEqual(resolved.find(({ id }) => id === 1)?.agent, {
        distribution: "local",
        spawn: { command: "/agent", args: [], cwd: "/repo", env: environment },
      });
      assert.deepStrictEqual(resolved.find(({ id }) => id === 2)?.error, {
        reason: "runner_unavailable",
        detail: "Not on PATH.",
      });

      yield* signIn(true);
      assert.deepStrictEqual(nativeEvents, [{ method: "session/update" }]);
      assert.deepStrictEqual(
        yield* coordinator.getAvailableCommands(instanceId),
        Option.some(commands),
      );
      assert.deepStrictEqual(
        yield* coordinator.getLiveConfiguration(instanceId),
        Option.some(configuration),
      );
      yield* coordinator.acceptUrlAuthentication({ instanceId, elicitationId: "sign-in-1" });
      yield* ortresd.received("acceptUrlAuthentication", 1);

      // ortresd withdraws an action that nobody answered.
      yield* Queue.offer(ortresd.messages, {
        _tag: "UrlAuthAction",
        instanceId,
        action: { elicitationId: "sign-in-2", url: "https://example.com/", message: "Sign in" },
      });
      yield* signIn(true);
      yield* Queue.offer(ortresd.messages, { _tag: "UrlAuthAction", instanceId, action: null });
      yield* signIn(false);
      assert.strictEqual(ortresd.called("acceptUrlAuthentication").length, 1);

      assert.isFalse(released);
      yield* Scope.close(scope, Exit.void);
      assert.isTrue(released);
    }).pipe(Effect.provide(AcpRegistryRuntimeCoordinator.layer), Effect.scoped),
  );

  it.live(
    "ends a cancelled sign-in once its agent is gone, and then what it was resolved with",
    () =>
      Effect.gen(function* () {
        const gone = yield* Deferred.make<null>();
        const ortresd = yield* fakeOrtresd({
          signIn: () => Stream.never,
          signInStop: () => Deferred.await(gone),
        });
        let released = 0;
        const agents: Agents = {
          resolve: (_settings, cwd) =>
            Effect.acquireRelease(
              Effect.succeed({
                distribution: "local" as const,
                spawn: { command: "/agent", args: [], cwd },
              }),
              () => Effect.sync(() => void (released += 1)),
            ),
        };
        const services = yield* connectTo(ortresd.url);
        const signingIn = yield* (yield* hostedSignIn(services, agents)).pipe(Effect.forkScoped);
        yield* ortresd.received("signIn");
        const request = { _tag: "Resolve", settings, cwd: "/repo", environment: {} } as const;
        yield* Queue.offer(ortresd.messages, { ...request, id: 1, signInId: "flow-1" });
        yield* ortresd.received("resolved");

        const cancelling = yield* Fiber.interrupt(signingIn).pipe(Effect.forkScoped);
        yield* ortresd.received("signInStop");
        assert.deepStrictEqual(ortresd.called("signInStop")[0]!.payload, { signInId: "flow-1" });
        assert.isUndefined(cancelling.pollUnsafe());
        assert.strictEqual(released, 0);
        yield* Deferred.succeed(gone, null);
        yield* Fiber.join(cancelling);
        assert.strictEqual(released, 1);

        // Only the agent of a session is still resolved, and it lives as long as the sessions do.
        yield* Queue.offerAll(ortresd.messages, [
          { ...request, id: 2, signInId: "flow-1" },
          { ...request, id: 3 },
        ]);
        yield* ortresd.received("resolved", 2);
        assert.deepStrictEqual(
          ortresd.called("resolved").map(({ payload }) => payload.id),
          [1, 3],
        );
        assert.strictEqual(released, 1);
      }).pipe(Effect.scoped),
  );

  it.live("stops the agent of a sign-in that is over", () =>
    Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd({ signIn: () => Stream.empty });
      assert.isTrue(yield* yield* hostedSignIn(yield* connectTo(ortresd.url)));
      assert.strictEqual(ortresd.called("signInStop").length, 1);
    }).pipe(Effect.scoped),
  );

  it.effect("cancels a sign-in after 30 seconds when ortresd does not stop its agent", () => {
    const log = collectWarnings();
    return Effect.gen(function* () {
      const ortresd = yield* fakeOrtresd({
        signIn: () => Stream.never,
        signInStop: () => Effect.never,
      });
      const signIn = yield* hostedSignIn(yield* connectTo(ortresd.url));
      const signingIn = yield* signIn.pipe(Effect.forkScoped);
      yield* ortresd.received("signIn");
      const cancelling = yield* Fiber.interrupt(signingIn).pipe(Effect.forkScoped);
      yield* ortresd.received("signInStop");
      yield* TestClock.adjust("30 seconds");
      yield* Fiber.join(cancelling);
      assert.strictEqual(
        log.warnings.filter((warning) => warning.includes("signInStop")).length,
        1,
      );
    }).pipe(Effect.provide(log.layer), Effect.scoped);
  });

  it.live("runs a continuation only while ortresd holds it as current", () =>
    Effect.gen(function* () {
      const dispatched = yield* Deferred.make<void>();
      const ortresd = yield* fakeOrtresd({
        dispatchContinuation: ({ id }: { readonly id: number }) =>
          id === 1
            ? Stream.concat(
                Stream.make({ _tag: "Current" as const }),
                Stream.fromEffectDrain(Deferred.await(dispatched)),
              )
            : Stream.empty,
        continuationDispatched: () => Deferred.succeed(dispatched, undefined).pipe(Effect.as(null)),
      });
      const { adapter } = yield* adapterOf(yield* connectTo(ortresd.url));
      const requests = yield* ProviderContinuationRequests.ProviderContinuationRequests;
      const scope = yield* Scope.make();
      yield* adapter.openSession(openInput).pipe(Scope.provide(scope));
      const wake = {
        _tag: "ContinuationRequest" as const,
        threadId,
        providerThreadId: providerThread.id,
        driver,
        detail: null,
        dispatchIfCurrent: true,
        clearIfCurrent: true,
        onRunEndedWithoutStarting: false,
      };
      yield* Queue.offerAll(ortresd.messages, [
        { ...wake, id: 1 },
        { ...wake, id: 2 },
      ]);
      const current = yield* requests.take;
      const stale = yield* requests.take;
      assert.strictEqual(current.threadId, threadId);
      assert.isUndefined(current.onRunEndedWithoutStarting);
      assert.deepStrictEqual(
        yield* current.dispatchIfCurrent!(Effect.succeed("dispatched")),
        Option.some("dispatched"),
      );
      let ran = false;
      assert.deepStrictEqual(
        yield* stale.dispatchIfCurrent!(Effect.sync(() => void (ran = true))),
        Option.none(),
      );
      assert.isFalse(ran);
      assert.deepStrictEqual(ortresd.called("continuationDispatched")[0]!.payload, { id: 1 });
      assert.strictEqual(
        yield* current.dispatchIfCurrent!(Effect.fail("no run")).pipe(Effect.flip),
        "no run",
      );
      yield* stale.clearIfCurrent!();
      assert.deepStrictEqual(ortresd.called("clearContinuation")[0]!.payload, { id: 2 });

      yield* Scope.close(scope, Exit.void);
      assert.deepStrictEqual(
        ortresd.called("releaseContinuation").map(({ payload }) => payload.id),
        [1, 2],
      );
    }).pipe(Effect.provide(ProviderContinuationRequests.layer), Effect.scoped),
  );

  it.effect("mirrors the tool session of its threads and does not hold a tool's answer", () => {
    const log = collectWarnings();
    return Effect.gen(function* () {
      let stalled = false;
      const ortresd = yield* fakeOrtresd({
        toolResultEpoch: () => (stalled ? Effect.never : Effect.succeed(7)),
        recordToolResult: () => (stalled ? Effect.never : Effect.succeed(null)),
      });
      const services = yield* connectTo(ortresd.url);
      const store = Context.get(services, McpProviderSessions.McpProviderSessions);
      const { adapter } = yield* adapterOf(services);
      yield* store.set(mcpConfig);
      yield* adapter.openSession(openInput);

      const elsewhere = ThreadId.make("thread-elsewhere");
      yield* store.set({ ...mcpConfig, threadId: elsewhere });
      yield* store.recordToolResult(elsewhere, "delegate_task", {}, { ok: true });
      assert.strictEqual(yield* store.toolResultEpoch(elsewhere), 1);
      assert.strictEqual(ortresd.called("setMcpSession").length, 1);
      assert.strictEqual(ortresd.called("recordToolResult").length, 0);

      const epoch = yield* store.toolResultEpoch(threadId);
      assert.strictEqual(epoch, 7);
      yield* store.recordToolResult(
        threadId,
        "delegate_task",
        { a: undefined, b: 1 },
        { ok: true },
        { providerSessionId: "mcp-credential-1", epoch },
      );
      assert.deepStrictEqual(ortresd.called("recordToolResult")[0]!.payload, {
        threadId,
        toolName: "delegate_task",
        input: { b: 1 },
        output: { ok: true },
        providerSessionId: "mcp-credential-1",
        epoch: 7,
      });

      stalled = true;
      const reading = yield* store.toolResultEpoch(threadId).pipe(Effect.forkScoped);
      yield* ortresd.received("toolResultEpoch", 2);
      yield* TestClock.adjust("2 seconds");
      assert.strictEqual(yield* Fiber.join(reading), Number.MAX_SAFE_INTEGER);
      const recording = yield* store
        .recordToolResult(threadId, "delegate_task", {}, { secret: "output" })
        .pipe(Effect.forkScoped);
      yield* ortresd.received("recordToolResult", 2);
      yield* TestClock.adjust("2 seconds");
      yield* Fiber.join(recording);
      assert.strictEqual(log.warnings.length, 2);
      assert.notInclude(log.warnings.join(), "secret");
      assert.notInclude(log.warnings.join(), TOKEN);

      // The thread moved to another provider while its old agent is still open.
      const other = ProviderInstanceId.make("claude");
      yield* store.set({ ...mcpConfig, providerSessionId: "2", providerInstanceId: other });
      assert.strictEqual(yield* store.toolResultEpoch(threadId), 2);
      assert.strictEqual(ortresd.called("setMcpSession").length, 1);
    }).pipe(Effect.provide(log.layer), Effect.scoped);
  });
});
