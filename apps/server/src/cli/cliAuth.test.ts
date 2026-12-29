// @effect-diagnostics nodeBuiltinImport:off - The fake ortresd holds the real SQLite lock and serves HTTP.
import * as NodeFS from "node:fs";
import * as NodeHttp from "node:http";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, describe, it } from "@effect/vitest";
import { AuthSessionId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as EnvironmentAuth from "../auth/EnvironmentAuth.ts";
import { AUTH_LOCK_FILE } from "../cloud/serviceProtocol.ts";
import * as ServerConfig from "../config.ts";
import * as CliAuth from "./cliAuth.ts";

const SECRET = "secret-of-this-run";
const TIME = "2030-01-02T03:04:05.000Z";
const LINK = { scopes: ["orchestration:read"], label: "Phone" } as const;
const ISSUED = {
  id: "link-1",
  credential: "PAIRING-CODE",
  scopes: ["orchestration:read"],
  subject: "one-time-token",
  label: "Phone",
  createdAt: TIME,
  expiresAt: TIME,
};

const layerHome = Layer.mergeAll(
  ServerConfig.layerTest(process.cwd(), { prefix: "cli-auth-" }).pipe(
    Layer.provide(NodeServices.layer),
  ),
  NodeServices.layer,
  NodeCrypto.layer,
);

const home = Effect.gen(function* () {
  const { stateDir, secretsDir } = yield* ServerConfig.ServerConfig;
  NodeFS.mkdirSync(secretsDir, { recursive: true });
  return {
    lockPath: NodePath.join(stateDir, AUTH_LOCK_FILE),
    channelPath: NodePath.join(secretsDir, "ortresd-cli.bin"),
  };
});

/** Takes the lock as ortresd does. `undefined` when it is refused. */
const takeOver = (lockPath: string) => {
  const db = new NodeSqlite.DatabaseSync(lockPath, { timeout: 0 });
  try {
    db.exec("BEGIN EXCLUSIVE;");
    return db;
  } catch {
    db.close();
    return undefined;
  }
};

const ortresdLock = (lockPath: string) =>
  Effect.acquireRelease(
    Effect.sync(() => takeOver(lockPath) ?? assert.fail("the lock is taken")),
    (db) => Effect.sync(() => db.isOpen && db.close()),
  );

const channelFile = (channelPath: string, port: number, over: Record<string, unknown> = {}) =>
  NodeFS.writeFileSync(
    channelPath,
    JSON.stringify({ version: 1, pid: process.pid, port, secret: SECRET, ...over }),
  );

type Request = { readonly headers: NodeHttp.IncomingHttpHeaders; readonly body: unknown };

/** What ortresd serves; `answer` may leave a request without a reply. */
const serve = Effect.fn("serve")(function* (
  answer: (request: Request, response: NodeHttp.ServerResponse) => void,
) {
  const requests: Array<Request> = [];
  const server = NodeHttp.createServer((message, response) => {
    let text = "";
    message.on("data", (chunk) => (text += String(chunk)));
    message.on("end", () => {
      assert.deepStrictEqual([message.method, message.url], ["POST", "/internal/cli"]);
      const request = { headers: message.headers, body: JSON.parse(text) as unknown };
      requests.push(request);
      answer(request, response);
    });
  });
  yield* Effect.acquireRelease(
    Effect.promise(
      () => new Promise<void>((resolve) => server.listen(0, "127.0.0.1", () => resolve())),
    ),
    () => Effect.promise(() => new Promise<void>((resolve) => server.close(() => resolve()))),
  );
  const address = server.address();
  return {
    requests,
    port: address !== null && typeof address === "object" ? address.port : 0,
  };
});

const reply = (response: NodeHttp.ServerResponse, status: number, body?: unknown) => {
  response.statusCode = status;
  response.end(body === undefined ? undefined : JSON.stringify(body));
};

/** Node's own sign-in, with a note of each write. */
const signInHere = (onWrite: () => void) => {
  const written: Array<string> = [];
  const layer = Layer.effect(
    EnvironmentAuth.EnvironmentAuth,
    Effect.gen(function* () {
      const mocked = yield* Layer.build(
        Layer.mock(EnvironmentAuth.EnvironmentAuth)({
          createPairingLink: (input) =>
            Effect.sync(() => {
              onWrite();
              written.push(`${input?.subject} ${input?.label}`);
              const time = DateTime.makeUnsafe(TIME);
              return {
                id: "here",
                credential: "HERE",
                scopes: [],
                subject: "one-time-token",
                createdAt: time,
                expiresAt: time,
              };
            }),
          revokeSession: () => Effect.sync(() => (written.push("revoke"), true)),
        }),
      );
      written.push("built");
      return Context.get(mocked, EnvironmentAuth.EnvironmentAuth);
    }),
  );
  return { written, layer };
};

const commands = (layer: Layer.Layer<EnvironmentAuth.EnvironmentAuth>, attempts?: number) =>
  Effect.map(Layer.build(CliAuth.layerOver(layer, attempts)), (built) =>
    Context.get(built, CliAuth.CliAuth),
  );

describe("sign-in for the t3 commands", () => {
  it.live("writes here when nobody owns it, and no takeover begins during the write", () =>
    Effect.gen(function* () {
      const { lockPath } = yield* home;
      const attempts: Array<string> = [];
      const local = signInHere(() => {
        // Another command may write at the same time; ortresd may not take over.
        const other = new NodeSqlite.DatabaseSync(lockPath, { timeout: 0 });
        other.exec("BEGIN; SELECT * FROM sqlite_schema;");
        other.close();
        const taken = takeOver(lockPath);
        attempts.push(taken === undefined ? "refused" : "taken");
        taken?.close();
      });
      const auth = yield* commands(local.layer);
      assert.strictEqual((yield* auth.createPairingLink(LINK)).credential, "HERE");
      assert.deepStrictEqual(local.written, ["built", "one-time-token Phone"]);
      assert.deepStrictEqual(attempts, ["refused"]);
      // Free again between the calls, so that a long command holds up no server.
      const taken = takeOver(lockPath);
      assert.isDefined(taken);
      taken?.close();
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("asks ortresd while it holds the lock, and touches nothing here", () =>
    Effect.gen(function* () {
      const { lockPath, channelPath } = yield* home;
      yield* ortresdLock(lockPath);
      const ortresd = yield* serve((_, response) => reply(response, 200, { value: ISSUED }));
      channelFile(channelPath, ortresd.port);
      const local = signInHere(() => {});
      const auth = yield* commands(local.layer);
      const issued = yield* auth.createPairingLink({ ...LINK, ttl: Duration.minutes(5) });
      assert.strictEqual(issued.credential, "PAIRING-CODE");
      assert.strictEqual(DateTime.formatIso(issued.expiresAt), TIME);
      assert.deepStrictEqual(local.written, []);
      const [request] = ortresd.requests;
      assert.deepStrictEqual(request?.body, {
        call: "createPairingLink",
        input: { ...LINK, ttlMs: 300_000 },
      });
      assert.strictEqual(request?.headers["x-ortres-cli"], SECRET);
      // ortresd refuses a request that has any of these.
      for (const header of ["origin", "cookie", "sec-fetch-site", "via", "x-forwarded-for"]) {
        assert.isUndefined(request?.headers[header], header);
      }
      assert.strictEqual(request?.headers.host, `127.0.0.1:${ortresd.port}`);
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("decides again for each call", () =>
    Effect.gen(function* () {
      const { lockPath, channelPath } = yield* home;
      const local = signInHere(() => {});
      const auth = yield* commands(local.layer);
      yield* auth.createPairingLink(LINK);
      const lock = yield* ortresdLock(lockPath);
      const ortresd = yield* serve((_, response) => reply(response, 200, { value: false }));
      channelFile(channelPath, ortresd.port);
      const session = AuthSessionId.make("session");
      assert.isFalse(yield* auth.revokeSession(session));
      lock.close();
      assert.isTrue(yield* auth.revokeSession(session));
      assert.deepStrictEqual(local.written, ["built", "one-time-token Phone", "revoke"]);
      assert.strictEqual(ortresd.requests.length, 1);
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("waits for an ortresd that is still starting", () =>
    Effect.gen(function* () {
      const { lockPath, channelPath } = yield* home;
      yield* ortresdLock(lockPath);
      let answers = 0;
      const ortresd = yield* serve((_, response) => {
        answers += 1;
        // The secret of the last run, then not open yet, then ready.
        if (answers === 1) return reply(response, 401);
        if (answers === 2) return reply(response, 503);
        return reply(response, 200, { value: true });
      });
      channelFile(channelPath, ortresd.port);
      const auth = yield* commands(signInHere(() => {}).layer);
      const revoked = yield* auth.revokePairingLink("link-1");
      assert.isTrue(revoked);
      assert.strictEqual(answers, 3);
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("changes nothing when the lock is held and nobody can be asked", () =>
    Effect.gen(function* () {
      const { lockPath, channelPath } = yield* home;
      yield* ortresdLock(lockPath);
      const wrongSecret = yield* serve((_, response) => reply(response, 401));
      // No file; a file of a killed run; not a file of this version.
      const stale = [
        () => NodeFS.rmSync(channelPath, { force: true }),
        () => channelFile(channelPath, wrongSecret.port, { pid: 2 ** 30 }),
        () => channelFile(channelPath, wrongSecret.port, { version: 2 }),
      ];
      for (const leave of stale) {
        leave();
        const local = signInHere(() => {});
        const error = yield* Effect.flip(commands(local.layer, 2));
        assert.strictEqual(error._tag, "CliAuthUnsettledError");
        assert.include(error.message, "nothing was changed");
        assert.deepStrictEqual(local.written, []);
      }
      assert.deepStrictEqual(wrongSecret.requests, []);
      // The secret is of another run.
      channelFile(channelPath, wrongSecret.port);
      const local = signInHere(() => {});
      const auth = yield* commands(local.layer, 2);
      const error = yield* Effect.flip(auth.createPairingLink(LINK));
      assert.strictEqual((error as Error).name, "CliAuthUnsettledError");
      assert.notInclude((error as Error).message, SECRET);
      assert.deepStrictEqual(local.written, []);
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("changes nothing when the lock cannot be read", () =>
    Effect.gen(function* () {
      const { lockPath } = yield* home;
      NodeFS.mkdirSync(lockPath);
      const local = signInHere(() => {});
      const error = yield* Effect.flip(commands(local.layer));
      assert.strictEqual(error._tag, "CliAuthLockError");
      assert.deepStrictEqual(local.written, []);
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("reports a refusal, and never repeats a call that may have been made", () =>
    Effect.gen(function* () {
      const { lockPath, channelPath } = yield* home;
      yield* ortresdLock(lockPath);
      for (const [answer, tag] of [
        [(response) => reply(response, 500, { error: "no" }), "CliAuthRefusedError"],
        [(response) => reply(response, 403), "CliAuthRefusedError"],
        [(response) => reply(response, 500), "CliAuthNoReplyError"],
        [
          (response) => reply(response, 200, { value: { ...ISSUED, id: 1 } }),
          "CliAuthNoReplyError",
        ],
        [(response) => response.destroy(), "CliAuthNoReplyError"],
      ] satisfies ReadonlyArray<
        readonly [(response: NodeHttp.ServerResponse) => unknown, string]
      >) {
        const ortresd = yield* serve((_, response) => void answer(response));
        channelFile(channelPath, ortresd.port);
        const auth = yield* commands(signInHere(() => {}).layer);
        const error = yield* Effect.flip(auth.createPairingLink(LINK));
        assert.strictEqual((error as Error).name, tag);
        assert.notInclude(String(error), "PAIRING-CODE");
        assert.strictEqual(ortresd.requests.length, 1);
      }
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );

  it.live("runs the first migrations and signs in for real beside no server", () =>
    Effect.gen(function* () {
      const auth = yield* Effect.map(Layer.build(CliAuth.layerRuntime), (built) =>
        Context.get(built, CliAuth.CliAuth),
      );
      const issued = yield* auth.createPairingLink(LINK);
      const listed = yield* auth.listPairingLinks();
      assert.deepStrictEqual(
        listed.map(({ id }) => id),
        [issued.id],
      );
      assert.isTrue(yield* auth.revokePairingLink(issued.id));
      const session = yield* auth.issueMcpClientSession({ label: "t3 thread cli" });
      assert.isTrue(yield* auth.revokeSession(session.sessionId));
    }).pipe(Effect.scoped, Effect.provide(layerHome)),
  );
});
