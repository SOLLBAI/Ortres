import * as NodeUtil from "node:util";

import { assert, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  SecretProviderId,
  SecretProviderKind,
  type SecretReference,
} from "@ortres/contracts";
import * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeHttpServer from "@effect/platform-node/NodeHttpServer";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Fiber from "effect/Fiber";
import * as Layer from "effect/Layer";
import * as Logger from "effect/Logger";
import * as Redacted from "effect/Redacted";
import * as References from "effect/References";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";
import { HttpRouter, HttpServer } from "effect/http";
import { Rpc, RpcGroup, RpcSerialization, RpcServer, RpcTest } from "effect/rpc";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as SecretResolverLayer from "../secrets/SecretResolver.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdNodeRequests from "./OrtresdNodeRequests.ts";
import * as OrtresdSecrets from "./OrtresdSecrets.ts";
import type { OrtresdSecretsRpcs } from "./OrtresdSecretsRpcs.ts";

const vault = SecretProviderId.make("vault");
const provider = {
  kind: SecretProviderKind.make("one_password"),
  label: "Team vault",
  config: { account: "example" },
};
const first: SecretReference = { provider: vault, reference: "op://a/b/c" };
const second: SecretReference = { provider: vault, reference: "op://a/b/d" };

type Handlers = {
  readonly [
    Current in RpcGroup.Rpcs<typeof OrtresdSecretsRpcs> as Current["_tag"]
  ]?: Rpc.ToHandlerFn<Current, never>;
};

const layerSettings = Layer.mock(Settings.ServerSettingsService)({
  getSettings: Effect.succeed({
    ...DEFAULT_SERVER_SETTINGS,
    secretProviders: { [vault]: provider },
  }),
});

const resolverOver = <E, R>(ortresd: Layer.Layer<OrtresdInternal.OrtresdInternal, E, R>) =>
  Layer.build(
    SecretResolverLayer.layerProxy.pipe(
      Layer.provide(ortresd),
      Layer.provide(layerSettings),
      Layer.provide(Layer.merge(NodeServices.layer, NodeCrypto.layer)),
    ),
  ).pipe(Effect.map(Context.get(SecretResolver.SecretResolver)));

const makeResolver = (handlers: Handlers) =>
  resolverOver(
    Layer.effect(
      OrtresdInternal.OrtresdInternal,
      RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
        disableFatalDefects: true,
      }).pipe(
        Effect.provide(
          OrtresdInternal.OrtresdInternalRpcs.toLayer({
            ...OrtresdInternalTestkit.tableDeferrals,
            ...OrtresdInternalTestkit.vcsDeferrals,
            ...handlers,
          }),
        ),
      ),
    ),
  );

/** Short: an error about broken JSON quotes ten characters of it. */
const HIDDEN = "s3cr3t";

/** ortresd's methods without their schemas, so that only the client finds an answer malformed. */
class UntypedRpcs extends RpcGroup.make(
  Rpc.make("internal.ping", { success: Schema.Unknown }),
  Rpc.make("internal.host.environment", { payload: Schema.Unknown, success: Schema.Unknown }),
  Rpc.make("internal.secrets.read", { payload: Schema.Unknown, success: Schema.Unknown }),
  Rpc.make("internal.vcs.nodeRequests", { success: Schema.Unknown, stream: true }),
) {}

/** JSON whose texts `spoil` changes on their way to the client. */
const spoiledJson = (spoil: (text: string) => string) =>
  Layer.succeed(RpcSerialization.RpcSerialization, {
    ...RpcSerialization.json,
    makeUnsafe: () => {
      const parser = RpcSerialization.json.makeUnsafe();
      return { ...parser, encode: (response) => spoil(String(parser.encode(response))) };
    },
  });

const wrongShape = (text: string) => text;
const notJson = (text: string) => text.replaceAll(`"${HIDDEN}"`, HIDDEN);

const connectToMalformed = Effect.fnUntraced(function* (spoil: (text: string) => string) {
  const handlers = UntypedRpcs.toLayer({
    "internal.ping": () => Effect.succeed("pong"),
    "internal.host.environment": () => Effect.succeed(null),
    "internal.secrets.read": () => Effect.succeed([HIDDEN, { value: HIDDEN }]),
    "internal.vcs.nodeRequests": () =>
      Stream.make({ id: HIDDEN, tag: "applySecret", payload: { value: HIDDEN } }),
  });
  const route = HttpRouter.add(
    "GET",
    "/internal",
    RpcServer.toHttpEffectWebsocket(UntypedRpcs).pipe(
      Effect.flatten,
      Effect.provide(Layer.mergeAll(handlers, spoiledJson(spoil))),
    ),
  );
  const services = yield* Layer.build(
    HttpRouter.serve(route, { disableListenLog: true }).pipe(
      Layer.provideMerge(NodeHttpServer.layerTest),
    ),
  );
  const origin = HttpServer.formatAddress(Context.get(services, HttpServer.HttpServer).address);
  const url = `${origin.replace(/^http/, "ws")}/internal`;
  return yield* Layer.build(OrtresdInternal.layer({ url, secret: Redacted.make("sidecar") })).pipe(
    Effect.map(Context.get(OrtresdInternal.OrtresdInternal)),
  );
});

/** All that reaches a logger, printed or not, and a wait for the first line that has `text`. */
const recordLogs = (text: string) => {
  const lines: Array<string> = [];
  const seen = Deferred.makeUnsafe<void>();
  // An error prints less than it holds, so its fields are read past its own way to print.
  const show = (value: unknown) =>
    NodeUtil.inspect(value, { depth: Infinity, customInspect: false, showHidden: true });
  const logger = Logger.make(({ message, cause }) => {
    const line = `${show(message)} ${show(cause)}`;
    lines.push(line);
    if (line.includes(text)) Deferred.doneUnsafe(seen, Exit.void);
  });
  const layer = Layer.merge(
    Logger.layer([logger], { mergeWithExisting: false }),
    Layer.succeed(References.MinimumLogLevel, "All"),
  );
  return { lines, layer, seen: Deferred.await(seen) };
};

it.effect("reads and forgets secrets in ortresd", () =>
  Effect.gen(function* () {
    const asked: Array<unknown> = [];
    const resolver = yield* makeResolver({
      "internal.secrets.read": (payload) => {
        asked.push(payload);
        return Effect.succeed(["value", null]);
      },
      "internal.secrets.invalidate": (payload) => {
        asked.push(payload);
        return Effect.succeed(null);
      },
    });
    assert.deepStrictEqual(yield* resolver.read([first, second]), ["value", undefined]);
    yield* resolver.read([first], { fresh: true });
    yield* resolver.invalidate([second]);
    yield* resolver.invalidate();
    const secretProviders = { vault: provider };
    assert.deepStrictEqual(asked, [
      { references: [first, second], fresh: false, secretProviders },
      { references: [first], fresh: true, secretProviders },
      { references: [second] },
      { references: null },
    ]);
    assert.deepStrictEqual(yield* resolver.read([]), []);
    assert.strictEqual(yield* resolver.label(vault), "Team vault");
    assert.strictEqual(yield* resolver.label(SecretProviderId.make("gone")), "gone");
  }).pipe(Effect.scoped),
);

it.effect("reads nothing when ortresd does not answer", () =>
  Effect.gen(function* () {
    const resolver = yield* makeResolver({});
    assert.deepStrictEqual(yield* resolver.read([first, second]), [undefined, undefined]);
    yield* resolver.invalidate();
  }).pipe(Effect.scoped),
);

it.effect("rebuilds the providers that read a secret with the value ortresd read", () =>
  Effect.gen(function* () {
    const applied: Array<unknown> = [];
    const payload = { reference: first, value: "value" };
    yield* Effect.gen(function* () {
      const handlers = yield* OrtresdSecrets.makeHandlers;
      assert.isTrue(Exit.isFailure(yield* Effect.exit(handlers.applySecret(payload))));
    }).pipe(Effect.provide(OrtresdSecrets.layer));
    yield* Effect.gen(function* () {
      const handlers = yield* OrtresdSecrets.makeHandlers;
      assert.isNull(yield* handlers.applySecret(payload));
      const refused = yield* Effect.exit(handlers.applySecret({ value: "hidden" }));
      assert.isTrue(Exit.isFailure(refused));
      assert.notInclude(JSON.stringify(refused), "hidden");
    }).pipe(
      Effect.provide(
        OrtresdSecrets.layerRegister.pipe(
          Layer.provideMerge(OrtresdSecrets.layer),
          Layer.provide(
            Layer.mock(ProviderRegistry.ProviderRegistry)({
              applySecretAndRefresh: (reference, value) =>
                Effect.sync(() => applied.push([reference, value])).pipe(Effect.as([])),
            }),
          ),
        ),
      ),
    );
    assert.deepStrictEqual(applied, [[first, "value"]]);
  }),
);

it.live.each([
  ["of the wrong shape", wrongShape],
  ["that is not JSON", notJson],
] as const)("logs no secret of an answer %s", ([, spoil]) => {
  const logs = recordLogs("ortresd did not answer for the secrets");
  return Effect.gen(function* () {
    const ortresd = yield* connectToMalformed(spoil);
    const resolver = yield* resolverOver(Layer.succeed(OrtresdInternal.OrtresdInternal, ortresd));
    // Another call that waits is told of a broken answer too.
    const bystander = yield* ortresd["internal.vcs.nodeRequests"]().pipe(
      Stream.runDrain,
      Effect.catchCause((cause) => Effect.logWarning("bystander", { cause })),
      Effect.forkScoped,
    );
    assert.deepStrictEqual(yield* resolver.read([first, second]), [undefined, undefined]);
    yield* logs.seen;
    yield* Fiber.join(bystander);
    assert.notInclude(logs.lines.join("\n"), HIDDEN);
  }).pipe(Effect.provide(logs.layer), Effect.scoped);
});

it.live.each([
  ["of the wrong shape", wrongShape],
  ["that is not JSON", notJson],
] as const)("logs no secret of a request %s", ([, spoil]) => {
  const logs = recordLogs("ortresd's request stream failed");
  return Effect.gen(function* () {
    const ortresd = yield* connectToMalformed(spoil);
    yield* OrtresdNodeRequests.serve({}).pipe(
      Effect.provideService(OrtresdInternal.OrtresdInternal, ortresd),
      Effect.forkScoped,
    );
    yield* logs.seen;
    assert.notInclude(logs.lines.join("\n"), HIDDEN);
  }).pipe(Effect.provide(logs.layer), Effect.scoped);
});
