import { SecretReference } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ProviderRegistry from "../provider/ProviderRegistry.ts";

type ApplySecret = ProviderRegistry.ProviderRegistry["Service"]["applySecretAndRefresh"];

/**
 * The provider registry is built above `layerVcs`, where ortresd's requests are served. `layerVcs`
 * provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdSecrets extends Context.Service<
  OrtresdSecrets,
  {
    readonly register: (apply: ApplySecret) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly apply: Effect.Effect<ApplySecret>;
  }
>()("ortres/ortresd/OrtresdSecrets") {}

export const layer = Layer.sync(OrtresdSecrets, () => {
  let registered: ApplySecret | null = null;
  return {
    register: Effect.fn("OrtresdSecrets.register")(function* (apply: ApplySecret) {
      yield* Effect.sync(() => {
        registered = apply;
      });
    }),
    apply: Effect.suspend(() =>
      registered === null
        ? Effect.die("No provider instances are registered yet")
        : Effect.succeed(registered),
    ),
  };
});

export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const secrets = yield* OrtresdSecrets;
    const providers = yield* ProviderRegistry.ProviderRegistry;
    yield* secrets.register(providers.applySecretAndRefresh);
  }),
);

const decodeApply = Schema.decodeUnknownEffect(
  Schema.Struct({ reference: SecretReference, value: Schema.String }),
);

/** For ortresd's `server.checkSecretSource`, which has just read the secret. */
export const makeHandlers = Effect.gen(function* () {
  const secrets = yield* OrtresdSecrets;
  return {
    applySecret: Effect.fn("OrtresdSecrets.applySecret")(function* (payload: unknown) {
      const { reference, value } = yield* decodeApply(payload).pipe(
        // Not the cause: it can hold the secret.
        Effect.catch(() => Effect.die("Invalid applySecret payload")),
      );
      const apply = yield* secrets.apply;
      yield* apply(reference, value);
      return null;
    }),
  };
});
