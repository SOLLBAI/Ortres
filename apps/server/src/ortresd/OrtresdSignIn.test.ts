import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AuthSessionId, type AuthClientSession } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as ConfigProvider from "effect/ConfigProvider";
import * as Context from "effect/Context";
import * as SecureRandom from "effect/crypto/SecureRandom";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import { HttpRouter, HttpServer, HttpServerRequest, HttpServerResponse } from "effect/http";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Queue from "effect/Queue";
import * as Scope from "effect/Scope";
import * as Stream from "effect/Stream";

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import * as PairingGrantStore from "../auth/PairingGrantStore.ts";
import * as SessionStore from "../auth/SessionStore.ts";
import * as ServerConfig from "../config.ts";
import * as ServerEnvironment from "../environment/ServerEnvironment.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdSignIn from "./OrtresdSignIn.ts";

const SESSION = AuthSessionId.make("session-1");
const TOKEN = "s3cret-token";
const expiresAt = DateTime.makeUnsafe("2030-01-01T00:00:00.000Z");

const session: AuthClientSession = {
  sessionId: SESSION,
  subject: "one-time-token",
  scopes: ["orchestration:read"],
  method: "bearer-access-token",
  client: { deviceType: "desktop" },
  issuedAt: expiresAt,
  expiresAt,
  lastConnectedAt: null,
  connected: true,
  current: false,
};

const request = HttpServerRequest.fromWeb(
  new Request("http://localhost:3773/ws?wsTicket=t", {
    headers: { authorization: `Bearer ${TOKEN}`, cookie: "a=1", "user-agent": "browser" },
  }),
);

type AuthHandlers = NonNullable<Parameters<typeof OrtresdInternalTestkit.serveFake>[2]>;

/** Sign-in as this server has it beside the ortresd of `environment`. */
const connect = Effect.fn("connect")(function* (environment: Record<string, string>) {
  const services = yield* Layer.build(
    OrtresdSignIn.layer.pipe(
      Layer.provide(
        ServerEnvironment.layerIdentity.pipe(Layer.provide(SecureRandom.layerWebCrypto)),
      ),
      Layer.provide(ServerConfig.layerTest(process.cwd(), { prefix: "ortresd-sign-in-" })),
      Layer.provide(NodeServices.layer),
      Layer.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env: environment }))),
    ),
  );
  return {
    auth: Context.get(services, EnvironmentAuth.EnvironmentAuth),
    sessions: Context.get(services, SessionStore.SessionStore),
    pairingLinks: Context.get(services, PairingGrantStore.PairingGrantStore),
  };
});

/** Beside an ortresd that answers `handlers`. `stop` ends that one. */
const start = Effect.fn("start")(function* (handlers: AuthHandlers) {
  const served = yield* Scope.fork(yield* Effect.scope);
  const ortresd = yield* OrtresdInternalTestkit.serveFake(
    {},
    {},
    {
      // A defect in the fake ends every call on its socket.
      "internal.auth.changes": () => Stream.never,
      ...handlers,
    },
  ).pipe(Scope.provide(served));
  const services = yield* connect(ortresd.environment);
  return { ...services, stop: Scope.close(served, Exit.void) };
});

/** An ortresd that may answer with what no schema allows. */
const serveRaw = Effect.fn("serveRaw")(function* (answer: (id: string, tag: string) => unknown) {
  const asked: Array<string> = [];
  const services = yield* Layer.build(
    HttpRouter.serve(
      HttpRouter.add(
        "GET",
        "/internal",
        Effect.gen(function* () {
          const socket = yield* (yield* HttpServerRequest.HttpServerRequest).upgrade;
          const { pull } = yield* socket.reader;
          const writer = yield* socket.writer;
          return yield* pull.pipe(
            Effect.flatMap((frames) =>
              Effect.forEach(frames, (frame) => {
                const message = JSON.parse(String(frame)) as Record<string, string>;
                if (message._tag !== "Request") return Effect.void;
                asked.push(message.tag!);
                return writer.write(JSON.stringify(answer(message.id!, message.tag!)));
              }),
            ),
            Effect.forever,
          );
        }).pipe(
          Effect.scoped,
          Effect.orElseSucceed(() => HttpServerResponse.empty()),
        ),
      ),
      { disableListenLog: true },
    ).pipe(Layer.provideMerge(NodeHttpServer.layerTest)),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  return {
    asked,
    environment: {
      ORTRES_ORTRESD_URL: `${origin.replace(/^http/, "ws")}/internal`,
      ORTRES_SIDECAR_SECRET: "secret",
    },
  };
});

const collectLogs = () => {
  const lines: Array<string> = [];
  const logger = Logger.make(({ message, cause }) => {
    lines.push(JSON.stringify(message), Cause.pretty(cause));
  });
  return { lines, layer: Logger.layer([logger], { mergeWithExisting: false }) };
};

describe("OrtresdSignIn", () => {
  it.live("sends ortresd what sign-in reads of a request, and nothing else", () =>
    Effect.gen(function* () {
      const asked: Array<unknown> = [];
      const { auth } = yield* start({
        "internal.auth.authenticate": (input) => {
          asked.push(input);
          return Effect.succeed({
            sessionId: SESSION,
            subject: "one-time-token",
            method: "bearer-access-token" as const,
            scopes: ["orchestration:read" as const],
            expiresAt,
          });
        },
      });
      const answer = yield* auth.authenticateWebSocketUpgrade(request, "media");
      assert.strictEqual(answer.sessionId, SESSION);
      assert.isFalse("proofKeyThumbprint" in answer);
      yield* auth.authenticateHttpRequest(request);
      const sent = {
        method: "GET",
        url: request.url,
        originalUrl: request.originalUrl,
        ...(request.protocol === undefined ? {} : { protocol: request.protocol }),
        headers: { authorization: `Bearer ${TOKEN}`, cookie: "a=1" },
      };
      assert.deepStrictEqual(asked, [
        { use: "media", request: sent },
        { use: "http", request: sent },
      ]);
    }).pipe(Effect.scoped),
  );

  it.live("passes a refusal on as Node's own", () =>
    Effect.gen(function* () {
      const { auth } = yield* start({
        "internal.auth.authenticate": () =>
          Effect.fail(
            new EnvironmentAuth.ServerAuthInvalidCredentialError({
              dpopFailureReason: "invalid_proof",
            }),
          ),
        "internal.auth.authenticateMcpClient": () =>
          Effect.fail(new EnvironmentAuth.ServerAuthMissingCredentialError({})),
        "internal.auth.consumeMcpApprovalCode": () =>
          Effect.fail(
            new EnvironmentAuth.ServerAuthMcpApprovalCodeError({ reason: "unknown_or_used" }),
          ),
      });
      const refused = yield* Effect.flip(auth.authenticateHttpRequest(request));
      assert.isTrue(EnvironmentAuth.isServerAuthCredentialError(refused));
      assert.strictEqual(
        refused._tag === "ServerAuthInvalidCredentialError" && refused.dpopFailureReason,
        "invalid_proof",
      );
      const missing = yield* Effect.flip(auth.authenticateMcpClient(request));
      assert.strictEqual(missing._tag, "ServerAuthMissingCredentialError");
      const code = yield* Effect.flip(auth.consumeMcpApprovalCode("CODE", "read-only"));
      assert.strictEqual(code._tag, "ServerAuthMcpApprovalCodeError");
    }).pipe(Effect.scoped),
  );

  it.live("refuses on a failure or a malformed answer, asks once, and quotes nothing", () => {
    const logs = collectLogs();
    return Effect.gen(function* () {
      const { asked, environment } = yield* serveRaw((requestId, tag) => ({
        _tag: "Exit",
        requestId,
        exit:
          tag === "internal.auth.authenticate"
            ? { _tag: "Failure", cause: [{ _tag: "Die", defect: `Unreadable: ${TOKEN}` }] }
            : {
                _tag: "Success",
                value: tag.startsWith("internal.auth.") ? { token: TOKEN } : null,
              },
      }));
      const { auth } = yield* connect(environment);
      const failed = yield* Effect.flip(auth.authenticateHttpRequest(request));
      assert.strictEqual(failed._tag, "ServerAuthSessionCredentialValidationError");
      const issue = auth.issueMcpClientSession({
        label: "agent",
        access: "read-only",
        peerLink: false,
        client: { deviceType: "bot" },
      });
      const malformed = yield* Effect.flip(issue);
      assert.strictEqual(malformed._tag, "ServerAuthSessionTokenIssueError");
      // A count no run has, so that a sign-in approved now is refused.
      assert.strictEqual(yield* auth.otherSessionRevocationCount, Number.MAX_SAFE_INTEGER);
      const once = asked.filter((tag) => /authenticate|issueMcp/.test(tag));
      assert.deepStrictEqual(once, [
        "internal.auth.authenticate",
        "internal.auth.issueMcpClientSession",
      ]);
      const told = [Cause.pretty(Cause.fail(failed)), Cause.pretty(Cause.fail(malformed))];
      assert.notInclude([...told, ...logs.lines].join("\n"), TOKEN);
    }).pipe(Effect.scoped, Effect.provide(logs.layer));
  });

  it.live("ends a socket's wait when ortresd revokes its session", () =>
    Effect.gen(function* () {
      const revoked = yield* Deferred.make<null>();
      const waiting = yield* Deferred.make<unknown>();
      const { sessions } = yield* start({
        "internal.auth.awaitInvalidation": (input) =>
          Effect.andThen(Deferred.succeed(waiting, input), Deferred.await(revoked)),
      });
      const socket = yield* Effect.forkChild(sessions.awaitInvalidation(SESSION, "key"));
      assert.deepStrictEqual(yield* Deferred.await(waiting), {
        sessionId: SESSION,
        proofKeyThumbprint: "key",
      });
      assert.isUndefined(socket.pollUnsafe());
      yield* Deferred.succeed(revoked, null);
      yield* Fiber.join(socket);
    }).pipe(Effect.scoped),
  );

  it.live("a lost connection ends every socket's wait and refuses who comes next", () =>
    Effect.gen(function* () {
      const waiting = yield* Deferred.make<void>();
      const { auth, sessions, stop } = yield* start({
        "internal.auth.awaitInvalidation": () =>
          Effect.andThen(Deferred.succeed(waiting, undefined), Effect.never),
      });
      const socket = yield* Effect.forkChild(Effect.flip(sessions.awaitInvalidation(SESSION)));
      yield* Deferred.await(waiting);
      yield* stop;
      const ended = yield* Fiber.join(socket);
      assert.strictEqual(ended._tag, "SessionCredentialVerificationError");
      const refused = yield* Effect.flip(auth.authenticateWebSocketUpgrade(request, "rpc"));
      assert.isTrue(EnvironmentAuth.isServerAuthInternalError(refused));
    }).pipe(Effect.scoped),
  );

  it.live("has ortresd count a socket until it closes", () =>
    Effect.gen(function* () {
      const events = yield* Queue.unbounded<string>();
      const { sessions } = yield* start({
        "internal.auth.connected": ({ sessionId }) =>
          Stream.make(null).pipe(
            Stream.concat(Stream.never),
            Stream.onStart(Queue.offer(events, `up ${sessionId}`)),
            Stream.ensuring(Queue.offer(events, `down ${sessionId}`)),
          ),
      });
      yield* sessions.markConnected(SESSION);
      yield* sessions.markConnected(SESSION);
      const up = `up ${SESSION}`;
      const down = `down ${SESSION}`;
      assert.deepStrictEqual(yield* Queue.takeN(events, 2), [up, up]);
      yield* sessions.markDisconnected(SESSION);
      assert.strictEqual(yield* Queue.take(events), down);
      yield* sessions.markDisconnected(SESSION);
      assert.strictEqual(yield* Queue.take(events), down);
    }).pipe(Effect.scoped),
  );

  it.live("tells both stores' readers of ortresd's changes, and to read again after a gap", () =>
    Effect.gen(function* () {
      const changes = yield* Queue.unbounded<
        | { readonly type: "ready" }
        | { readonly type: "clientUpserted"; readonly clientSession: AuthClientSession }
        | { readonly type: "pairingLinkRemoved"; readonly id: string }
      >();
      const { sessions, pairingLinks } = yield* start({
        "internal.auth.changes": () => Stream.fromQueue(changes),
      });
      const first = <A>(stream: Stream.Stream<A>, count: number) =>
        Effect.forkChild(Stream.runCollect(Stream.take(stream, count)), { startImmediately: true });
      const ofSessions = yield* first(sessions.streamChanges, 1);
      const ofLinks = yield* first(pairingLinks.streamChanges, 2);
      yield* Queue.offerAll(changes, [
        { type: "ready" },
        { type: "clientUpserted", clientSession: session },
        { type: "pairingLinkRemoved", id: "link" },
      ]);
      assert.deepStrictEqual(yield* Fiber.join(ofSessions), [
        { type: "clientUpserted", clientSession: session },
      ]);
      assert.deepStrictEqual(yield* Fiber.join(ofLinks), [
        { type: "connectDevicesChanged" },
        { type: "pairingLinkRemoved", id: "link" },
      ]);
    }).pipe(Effect.scoped),
  );

  it.live("sends text that ortresd can read, and no pairing link it would widen", () =>
    Effect.gen(function* () {
      const asked: Array<unknown> = [];
      const { auth } = yield* start({
        "internal.auth.consumeMcpApprovalCode": (input) => {
          asked.push(input.code);
          return Effect.succeed("read-only" as const);
        },
        "internal.auth.createPairingLink": (input) => {
          asked.push(input);
          return Effect.die("asked");
        },
      });
      yield* auth.consumeMcpApprovalCode("A\ud800B", "read-only");
      const bound = { scopes: ["orchestration:read"], proofKeyThumbprint: "key" } as const;
      assert.isTrue(Exit.isFailure(yield* Effect.exit(auth.createPairingLink(bound))));
      assert.deepStrictEqual(asked, ["A\ufffdB"]);
    }).pipe(Effect.scoped),
  );
});
