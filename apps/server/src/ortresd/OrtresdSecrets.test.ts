import { assert, it } from "@effect/vitest";
import {
  DEFAULT_SERVER_SETTINGS,
  SecretProviderId,
  SecretProviderKind,
  type SecretReference,
} from "@ortres/contracts";
import * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as NodeCrypto from "@effect/platform-node/NodeCrypto";
import * as NodeServices from "@effect/platform-node/NodeServices";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import { type Rpc, type RpcGroup, RpcTest } from "effect/rpc";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";
import * as SecretResolverLayer from "../secrets/SecretResolver.ts";
import * as Settings from "../serverSettings.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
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

const makeResolver = (handlers: Handlers) =>
  Layer.build(
    SecretResolverLayer.layerProxy.pipe(
      Layer.provide(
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
      ),
      Layer.provide(
        Layer.mock(Settings.ServerSettingsService)({
          getSettings: Effect.succeed({
            ...DEFAULT_SERVER_SETTINGS,
            secretProviders: { [vault]: provider },
          }),
        }),
      ),
      Layer.provide(Layer.merge(NodeServices.layer, NodeCrypto.layer)),
    ),
  ).pipe(Effect.map(Context.get(SecretResolver.SecretResolver)));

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
