// @effect-diagnostics nodeBuiltinImport:off - The records and their lock are files that both servers share.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodePlatformCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import { type ProviderAuthState, ProviderSetupError } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Option from "effect/Option";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as References from "effect/References";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import * as SecureRandom from "effect/crypto/SecureRandom";
import { HttpRouter, HttpServer, HttpServerResponse } from "effect/http";
import { Rpc, RpcSerialization, RpcServer } from "effect/rpc";

import * as ServerConfig from "../config.ts";
import { makeCodexChatGptAuth } from "../provider/CodexChatGptAuth.ts";
import {
  type CodexChatGptAuth,
  CodexChatGptAuthHost,
  codexChatGptConnection,
} from "../provider/CodexChatGptAuthHost.ts";
import {
  environmentId,
  expiredRecord,
  instanceId,
  makeOpenAi,
  makeProcess,
} from "../provider/CodexChatGptTestkit.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdProviderAuth from "./OrtresdProviderAuth.ts";
import type { ProviderAuthAsk } from "./OrtresdProviderAuthRpcs.ts";

const defaultReturnUrl = "http://localhost:7001/welcome";
const idle: ProviderAuthState = {
  instanceId,
  phase: "idle",
  flowId: null,
  authorizationUrl: null,
  expiresAt: null,
  message: null,
};

type Access = Effect.Effect<
  { readonly accessToken: string; readonly profileKey: string },
  ProviderSetupError
>;

interface Setup {
  readonly register?: () => Stream.Stream<ProviderAuthAsk>;
  /** ortresd's answer to a token request; its own renewal of the shared records without it. */
  readonly access?: (own: Access) => Effect.Effect<unknown, ProviderSetupError>;
  /** What this process does to import a profile. */
  readonly importProfile?: Import;
}

type Import = CodexChatGptAuth["controller"]["importProfile"];

const TOKEN_REQUEST = "internal.providerAuth.chatGptAccess";
/** ortresd's side, which can answer a token request with what Node cannot read. */
const serverRpcs = OrtresdInternal.OrtresdInternalRpcs.omit(TOKEN_REQUEST).add(
  Rpc.make(TOKEN_REQUEST, {
    payload: { registrationId: Schema.String, profileKey: Schema.optionalKey(Schema.String) },
    success: Schema.Unknown,
    error: ProviderSetupError,
  }),
);

/** A Node server and an ortresd that use the same records, with a lock of their own each. */
const setup = Effect.fnUntraced(function* (options: Setup = {}) {
  const openai = yield* makeOpenAi;
  openai.issue("refresh-0");
  const node = yield* makeProcess(openai.http);
  const other = yield* makeProcess(openai.http);
  const kept = codexChatGptConnection(
    yield* makeCodexChatGptAuth({ instanceId }).pipe(Effect.provide(other.context)),
  );
  // ortresd ends a renewal it began also when nobody waits for it any more.
  const ortresdAuth = {
    ...kept,
    access: kept.access.pipe(Effect.forkDetach, Effect.flatMap(Fiber.join)),
  };
  yield* node.sessions.write(expiredRecord);

  const calls: Array<{ readonly method: string; readonly payload: unknown }> = [];
  const asks = yield* Queue.unbounded<ProviderAuthAsk, Cause.Done>();
  const answers = yield* Queue.unbounded<number>();
  const states = yield* Queue.unbounded<ProviderAuthState>();
  const takenOver = yield* Deferred.make<void>();
  const called =
    <A, E>(method: string, effect: Effect.Effect<A, E>) =>
    (payload: unknown) =>
      Effect.sync(() => void calls.push({ method, payload })).pipe(Effect.andThen(effect));
  const layerHandlers = serverRpcs.toLayer({
    ...OrtresdInternalTestkit.tableDeferrals,
    ...OrtresdInternalTestkit.vcsDeferrals,
    "internal.providerAuth.registerChatGpt": (payload) => {
      calls.push({ method: "register", payload });
      return (
        options.register?.() ??
        Stream.concat(Stream.make({ _tag: "Registered" as const }), Stream.fromQueue(asks))
      );
    },
    "internal.providerAuth.answer": ({ id }) => Queue.offer(answers, id).pipe(Effect.as(null)),
    "internal.providerAuth.chatGptProfile": called(
      "profile",
      Effect.map(ortresdAuth.read, Option.getOrNull),
    ),
    "internal.providerAuth.chatGptAccess": called(
      "access",
      options.access?.(ortresdAuth.access) ?? ortresdAuth.access,
    ),
    "internal.providerAuth.removeMethod": called("removeMethod", Effect.succeed(idle)),
    "internal.providerAuth.refreshMethods": called("refreshMethods", Effect.succeed(null)),
    "internal.providerAuth.subscribe": () => Stream.fromQueue(states),
  });
  const services = yield* Layer.build(
    HttpRouter.serve(
      HttpRouter.add(
        "GET",
        "/internal",
        Effect.gen(function* () {
          return yield* yield* RpcServer.toHttpEffectWebsocket(serverRpcs);
        }).pipe(
          Effect.catchCause(() => Effect.succeed(HttpServerResponse.empty({ status: 500 }))),
          Effect.provide(Layer.mergeAll(layerHandlers, RpcSerialization.layerJson)),
        ),
      ),
      { disableListenLog: true },
    ).pipe(Layer.provideMerge(NodeHttpServer.layerTest)),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  const link = yield* Layer.build(
    OrtresdProviderAuth.layer.pipe(
      Layer.provide(
        OrtresdInternal.layer({
          url: `${origin.replace(/^http/, "ws")}/internal`,
          secret: Redacted.make("sidecar-secret"),
        }),
      ),
      Layer.provide(SecureRandom.layerWebCrypto),
    ),
  );
  yield* Context.get(link, OrtresdProviderAuth.OrtresdProviderAuth).attach({
    admit: (_id, _operation, _binding, close) => close,
    stopSessions: () => Effect.void,
  });
  const host = Context.get(link, CodexChatGptAuthHost);
  const inThisProcess = (profileKey?: string) =>
    makeCodexChatGptAuth({
      instanceId,
      ...(profileKey === undefined ? {} : { expectedProfileKey: profileKey }),
    });
  const connection = yield* host
    .make(
      { instanceId, defaultReturnUrl },
      inThisProcess().pipe(
        Effect.tap(() => Deferred.succeed(takenOver, undefined)),
        Effect.map((auth) =>
          options.importProfile === undefined
            ? auth
            : {
                ...auth,
                controller: { ...auth.controller, importProfile: options.importProfile },
              },
        ),
      ),
    )
    .pipe(Effect.provide(node.context));
  /** What the token pipe of managed Codex does for a session. */
  const sessionAccess = (profileKey: string) =>
    host
      .accessFor(
        { instanceId, profileKey },
        inThisProcess(profileKey).pipe(
          Effect.flatMap((auth) => codexChatGptConnection(auth).access),
        ),
      )
      .pipe(Effect.scoped, Effect.provide(node.context));
  return {
    openai,
    node,
    connection,
    sessionAccess,
    calls,
    methods: () => calls.map(({ method }) => method),
    states,
    ask: (ask: ProviderAuthAsk) => Queue.offer(asks, ask).pipe(Effect.asVoid),
    answered: Queue.take(answers),
    /** This process made a sign-in of its own. */
    takenOver: Deferred.await(takenOver),
    lose: Queue.end(asks).pipe(Effect.asVoid),
  };
});

/** Also what an error holds and does not print, such as the value a schema refused. */
const whole = (value: unknown) =>
  NodeUtil.inspect(value, {
    depth: Infinity,
    showHidden: true,
    customInspect: false,
    maxStringLength: null,
  });

/** Everything that a test logged, at every level. */
const provision = <A, E, R>(effect: (logs: () => string) => Effect.Effect<A, E, R>) => {
  const lines: Array<string> = [];
  const logger = Logger.make((entry) => {
    lines.push(whole([entry.message, entry.cause]));
  });
  return effect(() => lines.join("\n")).pipe(
    Effect.scoped,
    Effect.provide(
      ServerConfig.layerTest(process.cwd(), { prefix: "ortres-chatgpt-link-" }).pipe(
        Layer.provideMerge(
          Layer.mergeAll(
            NodeServices.layer,
            NodePlatformCrypto.layer,
            Logger.layer([logger], { mergeWithExisting: false }),
            Layer.succeed(References.MinimumLogLevel, "Trace"),
          ),
        ),
      ),
    ),
  );
};

const encodeUnknown = Schema.encodeSync(Schema.fromJsonString(Schema.Unknown));

it.live("gets its tokens from ortresd, and never a refresh token", () =>
  provision((logs) =>
    Effect.gen(function* () {
      const h = yield* setup();
      const access = yield* h.connection.access;
      assert.strictEqual(access.accessToken, "access-1");
      const profile = Option.getOrThrow(yield* h.connection.read);
      assert.deepStrictEqual(profile, {
        clientId: expiredRecord.clientId,
        email: expiredRecord.email,
        scopes: expiredRecord.scopes,
        profileKey: access.profileKey,
      });
      assert.deepStrictEqual(yield* h.sessionAccess(access.profileKey), access);
      yield* h.connection.controller.removeMethod!("chatgpt-profile:oaiapp_other");
      assert.deepStrictEqual(h.methods(), [
        "register",
        "access",
        "profile",
        "access",
        "removeMethod",
      ]);
      const [registered, , , session] = h.calls;
      assert.deepInclude(registered!.payload as object, {
        instanceId,
        environmentId,
        secretsDirectory: h.node.directory,
        defaultReturnUrl,
      });
      assert.deepInclude(session!.payload as object, { profileKey: access.profileKey });
      const sent = encodeUnknown([h.calls, access, profile]);
      for (const secret of ["refresh-0", "refresh-1", "identity-test"]) {
        assert.notInclude(sent, secret);
        assert.notInclude(logs(), secret);
      }
      assert.notInclude(logs(), "access-");
      assert.strictEqual(h.openai.renewals(), 1);
    }),
  ),
);

// The user returns to a server without ortresd, or ortresd dies: what it renewed must count.
it.live("goes on by itself with the token that ortresd was renewing when it was lost", () =>
  provision(() =>
    Effect.gen(function* () {
      const h = yield* setup();
      const paused = yield* h.openai.pause;
      const waiting = yield* h.connection.access.pipe(Effect.forkScoped);
      yield* Deferred.await(paused.spent);
      yield* h.lose;
      // Its renewal still runs and holds the lock, so this process has to wait for its token.
      yield* h.takenOver;
      yield* Deferred.succeed(paused.release, undefined);
      const access = yield* Fiber.join(waiting);
      assert.strictEqual(access.accessToken, "access-1");
      assert.deepStrictEqual(h.openai.refused, []);

      // From here on this process renews.
      yield* h.node.sessions.write({ ...(yield* h.node.sessions.read).sessions[0], expiresAt: 0 });
      assert.strictEqual((yield* h.sessionAccess(access.profileKey)).accessToken, "access-2");
      assert.strictEqual((yield* h.connection.access).accessToken, "access-2");
      assert.deepStrictEqual(h.methods(), ["register", "access"]);
      assert.deepStrictEqual(h.openai.refused, []);
    }),
  ),
);

it.live("renews by itself when ortresd cannot keep the sign-in", () =>
  provision((logs) =>
    Effect.gen(function* () {
      const h = yield* setup({ register: () => Stream.die("Only Node trusts these certificates") });
      const access = yield* h.connection.access;
      assert.strictEqual(access.accessToken, "access-1");
      assert.deepStrictEqual(yield* h.sessionAccess(access.profileKey), access);
      assert.deepStrictEqual(h.methods(), ["register"]);
      assert.include(logs(), "ortresd does not keep the sign-in of a provider");
    }),
  ),
);

it.live("passes on why ortresd has no token, and does not try itself", () =>
  provision(() =>
    Effect.gen(function* () {
      const refusal = new ProviderSetupError({
        instanceId,
        operation: "refresh",
        detail: "Your ChatGPT connection expired. Sign in again.",
      });
      const h = yield* setup({ access: () => Effect.fail(refusal) });
      for (const access of [h.connection.access, h.sessionAccess("key")]) {
        const refused = yield* access.pipe(Effect.flip);
        assert.strictEqual(refused.operation, "refresh");
        assert.strictEqual(refused.detail, refusal.detail);
      }
      assert.strictEqual(h.openai.renewals(), 0);
    }),
  ),
);

const MARKER = "marker-of-a-token";
const movedCredentials = {
  ...expiredRecord,
  clientId: "oaiapp_moved",
  accessToken: MARKER,
  refreshToken: MARKER,
  idToken: MARKER,
  issuer: "https://auth.openai.com",
};

it.live.each([
  { name: "an answer it cannot read", answer: { accessToken: MARKER, profileKey: { is: MARKER } } },
  { name: "a defect", answer: undefined },
])("quotes no token of $name", ({ answer }) =>
  provision((logs) =>
    Effect.gen(function* () {
      const h = yield* setup({
        access: () =>
          answer === undefined ? Effect.die({ accessToken: MARKER }) : Effect.succeed(answer),
      });
      h.openai.spend("refresh-0");
      const failures = yield* Effect.forEach(
        [h.connection.access, h.sessionAccess("key")],
        (access) => access.pipe(Effect.sandbox, Effect.flip),
      );
      for (const cause of failures) {
        assert.notInclude(whole(cause), MARKER);
      }
      assert.notInclude(logs(), MARKER);
    }),
  ),
);

it.live("lets sessions in after an import, and tells ortresd of it", () =>
  provision(() =>
    Effect.gen(function* () {
      const events: Array<string> = [];
      const changing = yield* Deferred.make<Effect.Effect<boolean>>();
      const h = yield* setup({
        importProfile: (_profile, stopSessions) =>
          Effect.gen(function* () {
            yield* stopSessions;
            events.push(
              `imported while changing: ${yield* Deferred.await(changing).pipe(Effect.flatten)}`,
            );
            return { ...idle, phase: "succeeded" as const };
          }),
      });
      const { controller } = h.connection;
      yield* Deferred.succeed(changing, controller.isChangingCredentials!);
      const running = yield* Deferred.make<void>();
      const session = yield* controller.withAccess!(
        Deferred.succeed(running, undefined).pipe(Effect.andThen(Effect.never)),
      ).pipe(Effect.exit, Effect.forkScoped);
      yield* Deferred.await(running);
      const imported = yield* controller.importProfile!(
        { registration: { clientId: "oaiapp_moved" }, credentials: movedCredentials },
        Effect.sync(() => void events.push("sessions stopped")),
      );
      assert.strictEqual(imported.phase, "succeeded");
      assert.deepStrictEqual(events, ["sessions stopped", "imported while changing: true"]);
      yield* Fiber.join(session);
      yield* controller.withAccess!(Effect.void);
      assert.deepStrictEqual(h.methods(), ["register", "refreshMethods"]);
      assert.notInclude(encodeUnknown(h.calls), MARKER);
    }),
  ),
);

it.live("imports a profile here, with sessions kept out and its tokens off the link", () =>
  provision((logs) =>
    Effect.gen(function* () {
      const h = yield* setup();
      const { controller } = h.connection;
      const { runsElsewhere, importProfile, isChangingCredentials } = controller;
      assert.isTrue(yield* runsElsewhere!);
      const profile = {
        registration: { clientId: "oaiapp_moved" },
        credentials: movedCredentials,
      };
      // Expired, so it is refused after it was looked at.
      const refused = yield* importProfile!(profile, Effect.void).pipe(Effect.flip);
      assert.strictEqual(refused.operation, "import");
      assert.isFalse(yield* isChangingCredentials!);
      yield* controller.withAccess!(Effect.void);

      yield* h.ask({ _tag: "Begin", id: 1, operation: "start" });
      yield* h.answered;
      const busy = yield* importProfile!(profile, Effect.void).pipe(Effect.flip);
      assert.strictEqual(busy.detail, "Finish or cancel the existing sign-in first.");
      assert.isTrue(yield* isChangingCredentials!);
      assert.deepStrictEqual(h.methods(), ["register"]);
      assert.notInclude(encodeUnknown(h.calls), MARKER);
      assert.notInclude(logs(), MARKER);
    }),
  ),
);

it.live("tells that a change ended only once it lets sessions in", () =>
  provision(() =>
    Effect.gen(function* () {
      const h = yield* setup();
      const { controller } = h.connection;
      const seen = yield* Queue.unbounded<string>();
      yield* h.ask({ _tag: "Begin", id: 1, operation: "start" });
      yield* h.answered;
      yield* controller.subscribe("managed-codex-snapshot").pipe(
        Stream.runForEach(({ phase }) =>
          controller.isChangingCredentials!.pipe(
            Effect.flatMap((changing) => Queue.offer(seen, `${phase} ${changing}`)),
          ),
        ),
        Effect.forkScoped,
      );
      yield* Queue.offer(h.states, { ...idle, phase: "verifying" });
      assert.strictEqual(yield* Queue.take(seen), "verifying true");
      yield* Queue.offer(h.states, { ...idle, phase: "succeeded" });
      // Asks are taken in order, so the state has come before this answer.
      yield* h.ask({ _tag: "StopSessions", id: 2 });
      yield* h.answered;
      yield* h.ask({ _tag: "Release", id: 1 });
      assert.strictEqual(yield* Queue.take(seen), "succeeded false");
    }),
  ),
);

it.live("leaves no lock behind", () =>
  provision(() =>
    Effect.gen(function* () {
      const h = yield* setup();
      yield* h.connection.access;
      const left = NodeFS.readdirSync(h.node.directory).filter((name) => name.endsWith(".lock"));
      assert.deepStrictEqual(left, []);
      assert.isTrue(
        NodeFS.existsSync(NodePath.join(h.node.directory, `${h.node.sessions.key}.bin`)),
      );
    }),
  ),
);
