import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import { assert, it } from "@effect/vitest";
import { type ProviderAuthState, ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import { AcpRegistryAuthHost } from "@ortres/provider-acp-registry/server";
import * as AcpRegistryRuntimeCoordinator from "@ortres/provider-acp-registry/server/AcpRegistryRuntimeCoordinator";
import * as AcpRegistrySupport from "@ortres/provider-acp-registry/server/AcpRegistrySupport";
import { AcpRegistrySettings } from "@ortres/provider-acp-registry/settings";
import type { ProviderAuthController } from "@ortres/provider-core/server/auth";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as TestClock from "effect/testing/TestClock";
import { HttpRouter, HttpServer, HttpServerResponse } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdProviderAuth from "./OrtresdProviderAuth.ts";
import type { ProviderAuthAsk } from "./OrtresdProviderAuthRpcs.ts";

const SECRET = "sidecar-secret";
const instanceId = ProviderInstanceId.make("agent");
const settings = Schema.decodeSync(AcpRegistrySettings)({ source: "local", commandPath: "agent" });
const state: ProviderAuthState = {
  instanceId,
  phase: "waiting",
  flowId: "flow-1",
  authorizationUrl: null,
  expiresAt: null,
  message: null,
};
const setupError = (operation: string, detail: string) =>
  new ProviderSetupError({ instanceId, operation, detail });

interface Registration {
  readonly payload: {
    readonly registrationId: string;
    readonly environment: Readonly<Record<string, string>>;
  };
  readonly ask: (ask: ProviderAuthAsk) => Effect.Effect<void>;
  readonly end: Effect.Effect<void>;
}

/** ortresd's internal socket, whose side of a sign-in the test plays. */
type Register = () => Stream.Stream<ProviderAuthAsk>;

const fakeOrtresd = Effect.fnUntraced(function* (register?: Register) {
  const registrations = yield* Queue.unbounded<Registration>();
  const answers = yield* Queue.unbounded<Record<string, unknown>>();
  const calls: Array<readonly [string, unknown]> = [];
  const call =
    <A>(method: string, value: A) =>
    (payload: unknown) =>
      Effect.sync(() => {
        calls.push([method, payload]);
        return value;
      });
  const layerHandlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
    ...OrtresdInternalTestkit.tableDeferrals,
    ...OrtresdInternalTestkit.vcsDeferrals,
    "internal.providerAuth.register": (payload) =>
      register?.() ??
      Stream.unwrap(
        Effect.gen(function* () {
          const asks = yield* Queue.unbounded<ProviderAuthAsk, Cause.Done>();
          yield* Queue.offer(registrations, {
            payload,
            ask: (ask) => Queue.offer(asks, ask).pipe(Effect.asVoid),
            end: Queue.end(asks).pipe(Effect.asVoid),
          });
          return Stream.concat(
            Stream.make({ _tag: "Registered" as const }),
            Stream.fromQueue(asks),
          );
        }),
      ),
    "internal.providerAuth.answer": ({ registrationId: _, ...answer }) =>
      Queue.offer(answers, answer).pipe(Effect.as(null)),
    "internal.providerAuth.start": call("start", state),
    "internal.providerAuth.respond": call("respond", state),
    "internal.providerAuth.complete": () =>
      Effect.fail(setupError("complete", "This sign-in does not accept a redirect URL.")),
    "internal.providerAuth.cancel": () => Effect.die("a defect with a secret"),
    "internal.providerAuth.logout": call("logout", state),
    "internal.providerAuth.subscribe": ({ registrationId }) =>
      Stream.concat(Stream.make({ ...state, message: registrationId }), Stream.never),
    "internal.providerAuth.invalidate": call("invalidate", null),
    "internal.providerAuth.refreshMethods": call("refreshMethods", null),
  });
  const services = yield* Layer.build(
    HttpRouter.serve(
      HttpRouter.add(
        "GET",
        "/internal",
        Effect.gen(function* () {
          return yield* yield* RpcServer.toHttpEffectWebsocket(OrtresdInternal.OrtresdInternalRpcs);
        }).pipe(
          Effect.catchCause(() => Effect.succeed(HttpServerResponse.empty({ status: 500 }))),
          Effect.provide(Layer.mergeAll(layerHandlers, RpcSerialization.layerJson)),
        ),
      ),
      { disableListenLog: true },
    ).pipe(Layer.provideMerge(NodeHttpServer.layerTest)),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return {
    url: `${origin.replace(/^http/, "ws")}/internal`,
    calls,
    registered: Queue.take(registrations),
    answer: Queue.take(answers),
  };
});

const setup = Effect.fnUntraced(function* (register?: Register) {
  const ortresd = yield* fakeOrtresd(register);
  const events: Array<string> = [];
  const log = (event: string) => Effect.sync(() => void events.push(event));
  const services = yield* Layer.build(
    OrtresdProviderAuth.layer.pipe(
      Layer.provide(OrtresdInternal.layer({ url: ortresd.url, secret: Redacted.make(SECRET) })),
      Layer.provide(SecureRandom.layerWebCrypto),
      Layer.provideMerge(AcpRegistryRuntimeCoordinator.layer),
    ),
  );
  let refused: string | undefined;
  yield* Context.get(services, OrtresdProviderAuth.OrtresdProviderAuth).attach({
    admit: (_id, operation, _binding, close) =>
      refused === undefined
        ? log(`admitted ${operation}`).pipe(Effect.andThen(close))
        : Effect.fail(setupError(operation, refused)),
    stopSessions: () => log("sessions stopped"),
  });
  const auth = yield* Context.get(services, AcpRegistryAuthHost)
    .make(
      {
        instanceId,
        settings,
        cwd: "/work",
        environment: { KEY: "value", ORTRES_SIDECAR_SECRET: SECRET, UNSET: undefined },
        onChanged: (authenticated) => log(`changed ${authenticated}`),
      },
      Effect.succeed({
        start: (_owner, stopSessions = Effect.void) =>
          stopSessions.pipe(Effect.andThen(log("in process: start")), Effect.as(state)),
        complete: () => Effect.succeed(state),
        cancel: () => Effect.succeed(state),
        logout: (stopSessions) =>
          stopSessions.pipe(Effect.andThen(log("in process: logout")), Effect.as(state)),
        subscribe: () => Stream.make({ ...state, message: "in process" }),
      } satisfies ProviderAuthController),
    )
    .pipe(
      Effect.provide(
        Layer.succeedContext(services).pipe(
          Layer.provideMerge(
            Layer.mock(AcpRegistrySupport.AcpRegistryCatalog, {
              inspect: () =>
                Effect.fail(
                  new AcpRegistrySupport.AcpRegistryError({
                    reason: "runner_unavailable",
                    detail: "No runner",
                  }),
                ),
              resolve: (_settings, cwd, env) =>
                Effect.acquireRelease(
                  log("agent made").pipe(
                    Effect.as({
                      distribution: "local" as const,
                      spawn: { command: "agent", args: [], cwd, env: env! },
                    }),
                  ),
                  () => log("agent removed"),
                ),
            }),
          ),
        ),
      ),
    );
  const coordinator = Context.get(
    services,
    AcpRegistryRuntimeCoordinator.AcpRegistryRuntimeCoordinator,
  );
  return {
    ortresd,
    events,
    auth: {
      ...auth,
      withAccess: auth.withAccess!,
      isChangingCredentials: auth.isChangingCredentials!,
      invalidate: auth.invalidate!,
      runsElsewhere: auth.runsElsewhere!,
    },
    coordinator,
    refuse: (detail: string) => {
      refused = detail;
    },
  };
});

it.live("keeps sessions out from the start of a change to its end", () =>
  Effect.gen(function* () {
    const { ortresd, events, auth } = yield* setup();
    const { payload, ask } = yield* ortresd.registered;
    assert.deepStrictEqual(payload.environment, { KEY: "value" });
    const running = yield* Deferred.make<void>();
    const admitted = yield* auth
      .withAccess(Deferred.succeed(running, undefined).pipe(Effect.andThen(Effect.never)))
      .pipe(Effect.exit, Effect.forkScoped);
    yield* Deferred.await(running);

    yield* ask({ _tag: "Begin", id: 1, operation: "start" });
    assert.deepStrictEqual(yield* ortresd.answer, { id: 1, value: null });
    assert.isTrue(yield* auth.isChangingCredentials);
    const refused = yield* auth.withAccess(Effect.void).pipe(Effect.flip);
    assert.strictEqual(refused.operation, "session");

    yield* ask({ _tag: "StopSessions", id: 2 });
    assert.deepStrictEqual(yield* ortresd.answer, { id: 2, value: null });
    yield* Fiber.join(admitted);
    yield* ask({ _tag: "Release", id: 2 });

    // What the agent uses stays until nothing of the change is left.
    yield* ask({ _tag: "Foreground", id: 3 });
    assert.deepStrictEqual(yield* ortresd.answer, { id: 3, value: null });
    yield* ask({ _tag: "Agent", id: 4 });
    assert.deepStrictEqual(yield* ortresd.answer, {
      id: 4,
      value: {
        distribution: "local",
        spawn: { command: "agent", args: [], cwd: "/work", env: { KEY: "value" } },
      },
    });
    yield* ask({ _tag: "Release", id: 4 });
    yield* ask({ _tag: "Release", id: 3 });
    yield* ask({ _tag: "Changed", id: 5, authenticated: true });
    assert.deepStrictEqual(yield* ortresd.answer, { id: 5, value: null });
    assert.deepStrictEqual(events, [
      "admitted start",
      "sessions stopped",
      "agent made",
      "changed true",
    ]);
    yield* ask({ _tag: "Release", id: 1 });
    // Asks are taken in order, so this answer comes after the release.
    yield* ask({ _tag: "StopSessions", id: 6 });
    yield* ortresd.answer;
    assert.deepStrictEqual(events.slice(-2), ["agent removed", "sessions stopped"]);
    assert.isFalse(yield* auth.isChangingCredentials);
    yield* auth.withAccess(Effect.void);
  }).pipe(Effect.scoped),
);

it.live("says why it did not do what it was asked", () =>
  Effect.gen(function* () {
    const { ortresd, auth, refuse } = yield* setup();
    const { ask } = yield* ortresd.registered;
    refuse("Another account changes.");
    yield* ask({ _tag: "Begin", id: 1, operation: "logout" });
    assert.deepStrictEqual(yield* ortresd.answer, {
      id: 1,
      error: { operation: "logout", detail: "Another account changes." },
    });
    assert.isFalse(yield* auth.isChangingCredentials);
    yield* ask({ _tag: "Inspect", id: 2 });
    assert.deepStrictEqual(yield* ortresd.answer, {
      id: 2,
      error: { reason: "runner_unavailable", detail: "No runner" },
    });
  }).pipe(Effect.scoped),
);

it.live("takes a probe's turn back for a session that starts", () =>
  Effect.gen(function* () {
    const { ortresd, coordinator } = yield* setup();
    const { ask } = yield* ortresd.registered;
    yield* ask({ _tag: "Probe", id: 1 });
    assert.deepStrictEqual(yield* ortresd.answer, { id: 1, value: true });
    yield* coordinator.withForegroundStartup(
      `local:${instanceId}`,
      Effect.gen(function* () {
        assert.deepStrictEqual(yield* ortresd.answer, { id: 1, value: false });
        yield* ask({ _tag: "Probe", id: 2 });
        assert.deepStrictEqual(yield* ortresd.answer, { id: 2, value: false });
      }),
    );
  }).pipe(Effect.scoped),
);

it.live("passes a client's requests on with its session", () =>
  Effect.gen(function* () {
    const { ortresd, auth } = yield* setup();
    const { payload } = yield* ortresd.registered;
    yield* auth.start("session-1", Effect.die("ortresd asks for this"), "browser");
    yield* auth.logout(Effect.die("ortresd asks for this"));
    yield* auth.invalidate;
    const { registrationId } = payload;
    assert.deepStrictEqual(ortresd.calls, [
      ["start", { ownerSessionId: "session-1", input: { instanceId, methodId: "browser" } }],
      ["logout", { ownerSessionId: "", input: { instanceId } }],
      ["invalidate", { registrationId }],
    ]);
    const refused = yield* auth
      .complete("session-1", { flowId: "flow-1", callbackUrl: "http://localhost/" })
      .pipe(Effect.flip);
    assert.strictEqual(refused.detail, "This sign-in does not accept a redirect URL.");
    const lost = yield* auth.cancel("session-1", "flow-1").pipe(Effect.flip);
    assert.strictEqual(lost.detail, "Could not reach the provider's sign-in. Try again.");
    assert.isUndefined(lost.cause);
  }).pipe(Effect.scoped),
);

it.live("signs in within this server once ortresd is gone", () =>
  Effect.gen(function* () {
    const { ortresd, auth, events } = yield* setup();
    const { payload, ask, end } = yield* ortresd.registered;
    const seen = yield* Queue.unbounded<string | null>();
    yield* auth.subscribe("session-1").pipe(
      Stream.runForEach(({ message }) => Queue.offer(seen, message)),
      Effect.forkScoped,
    );
    assert.strictEqual(yield* Queue.take(seen), payload.registrationId);
    const running = yield* Deferred.make<void>();
    const session = yield* auth
      .withAccess(Deferred.succeed(running, undefined).pipe(Effect.andThen(Effect.never)))
      .pipe(Effect.exit, Effect.forkScoped);
    yield* Deferred.await(running);
    yield* ask({ _tag: "Begin", id: 1, operation: "start" });
    yield* ortresd.answer;
    assert.isTrue(yield* auth.runsElsewhere);

    yield* end;
    assert.strictEqual(yield* Queue.take(seen), "in process");
    assert.isFalse(yield* auth.runsElsewhere);
    assert.isFalse(yield* auth.isChangingCredentials);
    yield* auth.withAccess(Effect.void);

    // The session that ran before ortresd was gone stops as well.
    yield* auth.start(
      "session-1",
      Effect.sync(() => void events.push("asked to stop")),
    );
    yield* Fiber.join(session);
    yield* auth.logout(Effect.void);
    assert.deepStrictEqual(events.slice(-3), [
      "asked to stop",
      "in process: start",
      "in process: logout",
    ]);
    assert.deepStrictEqual(ortresd.calls, []);
  }).pipe(Effect.scoped),
);

it.live("signs in within this server when ortresd cannot keep the sign-in", () =>
  Effect.gen(function* () {
    const { auth, events } = yield* setup(() => Stream.die("Unknown request tag"));
    yield* auth.start("session-1", Effect.void);
    assert.strictEqual(events.at(-1), "in process: start");
  }).pipe(Effect.scoped),
);

it.effect("waits a short while for an ortresd that does not answer, and never for sessions", () =>
  Effect.gen(function* () {
    const { auth, events } = yield* setup(() => Stream.never);
    yield* auth.withAccess(Effect.void);
    const started = yield* auth.start("session-1", Effect.void).pipe(Effect.forkScoped);
    yield* TestClock.adjust("10 seconds");
    yield* Fiber.join(started);
    assert.strictEqual(events.at(-1), "in process: start");
  }).pipe(Effect.scoped),
);

it.effect("is not there while this server runs alone", () =>
  Effect.gen(function* () {
    const services = yield* Layer.build(OrtresdProviderAuth.layerFromEnvironment);
    const host = Context.getOption(
      services as Context.Context<AcpRegistryAuthHost>,
      AcpRegistryAuthHost,
    );
    assert.isTrue(Option.isNone(host));
  }).pipe(
    Effect.provide(
      Layer.mergeAll(
        SecureRandom.layerWebCrypto,
        ConfigProvider.layer(ConfigProvider.fromEnv({ env: {} })),
      ),
    ),
    Effect.scoped,
  ),
);
