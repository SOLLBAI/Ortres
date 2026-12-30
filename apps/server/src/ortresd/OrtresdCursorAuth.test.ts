import type { SdkLoginOptions, StoredSdkCredentials } from "@cursor/sdk";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import { assert, it } from "@effect/vitest";
import { ProviderInstanceId, ProviderSetupError } from "@ortres/contracts";
import {
  CursorAuthHost,
  loadCursorSdk,
  type CursorAuthOptions,
} from "@ortres/provider-cursor/server/CursorAuthHost";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Queue from "effect/Queue";
import * as Redacted from "effect/Redacted";
import * as Stream from "effect/Stream";
import * as SecureRandom from "effect/crypto/SecureRandom";
import { HttpRouter, HttpServer, HttpServerResponse } from "effect/http";
import { RpcSerialization, RpcServer } from "effect/rpc";

import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdProviderAuth from "./OrtresdProviderAuth.ts";
import type { ProviderAuthAsk } from "./OrtresdProviderAuthRpcs.ts";

const { InMemoryCredentialStore } = loadCursorSdk();
const instanceId = ProviderInstanceId.make("cursor");
const url = "https://cursor.com/loginDeepControl?challenge=test-challenge";
const credentials: StoredSdkCredentials = {
  version: 1,
  backendUrl: "https://api2.cursor.sh",
  apiKey: "test-only-browser-key",
  createdAtMs: 100,
  email: "cursor@example.com",
};
const changing = "Cursor sign-in or sign-out is in progress. Try again after it finishes.";

interface Setup {
  readonly register?: () => Stream.Stream<ProviderAuthAsk>;
  readonly login?: (options: SdkLoginOptions) => Promise<void>;
  readonly onChanged?: CursorAuthOptions["onChanged"];
}

/** A Node server whose ortresd the test plays. */
const setup = Effect.fnUntraced(function* (options: Setup = {}) {
  const registrations: Array<unknown> = [];
  const asks = yield* Queue.unbounded<ProviderAuthAsk, Cause.Done>();
  const answers = yield* Queue.unbounded<Record<string, unknown>>();
  const layerHandlers = OrtresdInternal.OrtresdInternalRpcs.toLayer({
    ...OrtresdInternalTestkit.tableDeferrals,
    ...OrtresdInternalTestkit.vcsDeferrals,
    "internal.providerAuth.registerCursor": ({ registrationId: _, ...payload }) => {
      registrations.push(payload);
      return (
        options.register?.() ??
        Stream.concat(Stream.make({ _tag: "Registered" as const }), Stream.fromQueue(asks))
      );
    },
    "internal.providerAuth.answer": ({ registrationId: _, ...answer }) =>
      Queue.offer(answers, answer).pipe(Effect.as(null)),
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
  const store = new InMemoryCredentialStore();
  const auth = yield* Context.get(link, CursorAuthHost)
    .make({
      instanceId,
      displayName: "Personal Cursor",
      enabled: true,
      store,
      onChanged: options.onChanged ?? (() => Effect.void),
      login: async (login) => {
        login.onLoginUrl?.(url);
        await options.login?.(login);
        await login.store?.save(credentials);
        return { apiKey: credentials.apiKey, email: credentials.email!, apiKeyExpiresAtMs: 0 };
      },
    })
    .pipe(
      Effect.provide(
        SecureRandom.layerWebCrypto.pipe(
          Layer.provideMerge(
            Layer.mock(ServerSecretStore.ServerSecretStore, { directory: "/secrets" }),
          ),
        ),
      ),
    );
  return {
    auth,
    store,
    registrations,
    ask: (ask: ProviderAuthAsk) => Queue.offer(asks, ask).pipe(Effect.asVoid),
    answered: Queue.take(answers),
  };
});

it.live("runs the SDK's login for ortresd and leaves saving the key to it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const h = yield* setup();
      yield* h.ask({ _tag: "CursorLogin", id: 1, apiKeyName: "Ortres - Personal Cursor" });
      assert.deepStrictEqual(yield* h.answered, { id: 1, value: { url } });
      assert.deepStrictEqual(yield* h.answered, { id: 1, value: { credentials } });
      assert.isUndefined(yield* Effect.promise(() => h.store.load()));
      assert.deepStrictEqual(h.registrations, [
        {
          instanceId,
          displayName: "Personal Cursor",
          enabled: true,
          apiKeyConfigured: false,
          secretsDirectory: "/secrets",
        },
      ]);
    }),
  ),
);

it.live("aborts the login once ortresd releases it", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const aborted = Promise.withResolvers<void>();
      const h = yield* setup({
        login: (login) =>
          new Promise<void>(() => {
            login.signal?.addEventListener("abort", () => aborted.resolve());
          }),
      });
      yield* h.ask({ _tag: "CursorLogin", id: 1, apiKeyName: "key" });
      yield* h.answered;
      yield* h.ask({ _tag: "Release", id: 1 });
      yield* Effect.promise(() => aborted.promise);
    }),
  ),
);

it.live("tells ortresd only how a failed login's message began", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const { AuthenticationError: _, CursorSdkError } = loadCursorSdk();
      const h = yield* setup({
        login: () =>
          Promise.reject(new CursorSdkError("Login failed or timed out: test-only-secret")),
      });
      yield* h.ask({ _tag: "CursorLogin", id: 1, apiKeyName: "key" });
      yield* h.answered;
      assert.deepStrictEqual(yield* h.answered, {
        id: 1,
        value: { failed: "Login failed or timed out" },
      });
    }),
  ),
);

it.live("admits no session while ortresd changes the sign-in, and reads the key it saved", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const rejected = new ProviderSetupError({
        instanceId,
        operation: "start",
        detail: "Account rejected.",
      });
      const h = yield* setup({ onChanged: () => Effect.fail(rejected) });
      yield* h.ask({ _tag: "Begin", id: 1, operation: "start" });
      assert.deepStrictEqual(yield* h.answered, { id: 1, value: null });
      const session = yield* Effect.flip(Effect.scoped(h.auth.withAccess(Effect.void)));
      assert.deepInclude(session, { operation: "session", detail: changing });
      const key = yield* Effect.flip(h.auth.requireApiKey);
      assert.deepInclude(key, { operation: "credentials", detail: changing });

      yield* Effect.promise(() => h.store.save(credentials));
      yield* h.ask({ _tag: "Changed", id: 2, authenticated: true });
      assert.deepStrictEqual(yield* h.answered, {
        id: 2,
        error: { operation: "start", detail: "Account rejected." },
      });
      yield* h.ask({ _tag: "Release", id: 1 });
      // Asks run in order: the answer to this one comes after the release.
      yield* h.ask({ _tag: "StopSessions", id: 3 });
      yield* h.answered;
      assert.strictEqual(yield* h.auth.requireApiKey, credentials.apiKey);
      yield* Effect.scoped(h.auth.withAccess(Effect.void));
    }),
  ),
);

it.live("signs in within this server when ortresd cannot keep the sign-in", () =>
  Effect.scoped(
    Effect.gen(function* () {
      const h = yield* setup({ register: () => Stream.die("no") });
      yield* h.auth.controller.start("owner");
      yield* h.auth.controller.subscribe("owner").pipe(
        Stream.filter((state) => state.phase === "succeeded"),
        Stream.runHead,
      );
      assert.strictEqual((yield* Effect.promise(() => h.store.load()))?.apiKey, credentials.apiKey);
      assert.strictEqual(yield* h.auth.requireApiKey, credentials.apiKey);
    }),
  ),
);
