// @effect-diagnostics nodeBuiltinImport:off - The records and their lock are files that two servers share.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";
import * as NodePlatformCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import { assert, it } from "@effect/vitest";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Result from "effect/Result";

import * as ServerConfig from "../config.ts";
import { makeCodexChatGptAuth } from "./CodexChatGptAuth.ts";
import {
  expiredRecord,
  instanceId,
  makeOpenAi,
  makeProcess,
  REUSED,
} from "./CodexChatGptTestkit.ts";

const provision = <A, E, R>(effect: Effect.Effect<A, E, R>) =>
  effect.pipe(
    Effect.scoped,
    Effect.provide(
      ServerConfig.layerTest(process.cwd(), { prefix: "ortres-chatgpt-records-" }).pipe(
        Layer.provideMerge(Layer.mergeAll(NodeServices.layer, NodePlatformCrypto.layer)),
      ),
    ),
  );

const makeServer = Effect.fnUntraced(function* (openai: Effect.Success<typeof makeOpenAi>) {
  const server = yield* makeProcess(openai.http);
  const auth = yield* makeCodexChatGptAuth({ instanceId }).pipe(Effect.provide(server.context));
  return { ...server, auth };
});

// Records that both servers must read and write alike. The Rust side of the same cases is in
// `rust/crates/ortresd/src/provider_sign_in/chat_gpt_tests.rs`.
const cases: ReadonlyArray<{
  readonly name: string;
  readonly spent?: boolean;
  readonly before: { readonly sessions: unknown; readonly registrations: unknown };
  readonly after: unknown;
}> = JSON.parse(
  NodeFS.readFileSync(
    NodeURL.fileURLToPath(
      new URL("../../../../rust/fixtures/chatgpt_records/cases.json", import.meta.url),
    ),
    "utf8",
  ),
);

it.effect.each(cases)("renews a saved connection as ortresd does: $name", (recorded) =>
  provision(
    Effect.gen(function* () {
      const openai = yield* makeOpenAi;
      if (!recorded.spent) openai.issue("refresh-0");
      const server = yield* makeServer(openai);
      yield* server.sessions.write(recorded.before.sessions);
      yield* server.registrations.write(recorded.before.registrations);
      const renewed = yield* server.auth.access.pipe(Effect.result);
      const after = {
        result: Result.isSuccess(renewed)
          ? {
              accessToken: renewed.success.accessToken,
              profileKey: yield* server.auth.profileKey(renewed.success),
            }
          : { operation: renewed.failure.operation, detail: renewed.failure.detail },
        sessions: yield* server.sessions.read,
        registrations: yield* server.registrations.read,
      };
      assert.deepStrictEqual(after, recorded.after);
    }),
  ),
);

it.live("two servers that renew at once spend one refresh token", () =>
  provision(
    Effect.gen(function* () {
      const openai = yield* makeOpenAi;
      openai.issue("refresh-0");
      const first = yield* makeServer(openai);
      const second = yield* makeServer(openai);
      yield* first.sessions.write(expiredRecord);
      const paused = yield* openai.pause;
      const renewals = yield* Effect.forEach([first, second], ({ auth }) => auth.access, {
        concurrency: "unbounded",
      }).pipe(Effect.forkScoped);
      yield* Deferred.await(paused.spent);
      assert.isTrue(NodeFS.existsSync(lockOf(first)));
      yield* Deferred.succeed(paused.release, undefined);
      const tokens = yield* Fiber.join(renewals);
      assert.deepStrictEqual(
        tokens.map(({ accessToken }) => accessToken),
        ["access-1", "access-1"],
      );
      assert.strictEqual(openai.renewals(), 1);
      assert.deepStrictEqual(openai.refused, []);
      assert.strictEqual(Option.getOrThrow(yield* second.auth.read).refreshToken, "refresh-1");
    }),
  ),
);

const lockOf = (server: {
  readonly directory: string;
  readonly sessions: { readonly key: string };
}) => NodePath.join(server.directory, `${server.sessions.key}.bin.lock`);

// ortresd holds the lock the same way: `renews_at_once_with_another_server` in the Rust tests.
it.live("waits for a renewal of ortresd and takes the token it saved", () =>
  provision(
    Effect.gen(function* () {
      const openai = yield* makeOpenAi;
      openai.issue("refresh-0");
      const server = yield* makeServer(openai);
      yield* server.sessions.write(expiredRecord);
      NodeFS.mkdirSync(lockOf(server));
      const access = yield* server.auth.access.pipe(Effect.forkScoped);
      openai.spend("refresh-0");
      yield* server.sessions.write({
        activeClientId: "oaiapp_test",
        sessions: [
          { ...expiredRecord, accessToken: "access-1", refreshToken: "refresh-1", expiresAt: 1e15 },
        ],
      });
      NodeFS.rmdirSync(lockOf(server));
      assert.strictEqual((yield* Fiber.join(access)).accessToken, "access-1");
      assert.deepStrictEqual(openai.refused, []);
    }),
  ),
);

// The new token is lost with the process that asked for it. Nothing on disk says so, and the
// identity provider only says that the old one was used, so the user has to sign in again.
it.live(
  "a server killed between the answer and the save leaves a sign-in that must be renewed",
  () =>
    provision(
      Effect.gen(function* () {
        const openai = yield* makeOpenAi;
        openai.issue("refresh-0");
        const server = yield* makeServer(openai);
        yield* server.sessions.write(expiredRecord);
        openai.spend("refresh-0");
        NodeFS.mkdirSync(lockOf(server));
        // Older than a lock lives.
        NodeFS.utimesSync(lockOf(server), 1, 1);

        const refused = yield* server.auth.access.pipe(Effect.flip);
        assert.strictEqual(refused.operation, "refresh");
        assert.notInclude(refused.detail, REUSED);
        assert.deepStrictEqual(openai.refused, ["refresh-0"]);
        assert.isTrue(Option.isNone(yield* server.auth.read));
        assert.isFalse(NodeFS.existsSync(lockOf(server)));
        // It is not tried again.
        assert.strictEqual((yield* server.auth.access.pipe(Effect.flip)).operation, "access");
        assert.lengthOf(openai.refused, 1);
      }),
    ),
);
