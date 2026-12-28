import * as SecretResolverCore from "@ortres/secret-provider-core/server/SecretResolver";
import type { ServerSettings } from "@ortres/contracts";
import * as Cause from "effect/Cause";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import { BUILT_IN_SECRET_PROVIDER_DRIVER_LIST } from "./secretProviderDefinitions.ts";
import * as OrtresdInternal from "../ortresd/OrtresdInternal.ts";
import * as OrtresdTables from "../ortresd/OrtresdTables.ts";
import * as Settings from "../serverSettings.ts";

const readSecretProviders = Effect.map(Settings.ServerSettingsService, (serverSettings) =>
  serverSettings.getSettings.pipe(
    Effect.map((settings) => settings.secretProviders),
    Effect.orElseSucceed((): ServerSettings["secretProviders"] => ({})),
  ),
);

/** Past several reads in turn, each of which may wait 45 s for an unlock. */
const READ_TIMEOUT = Duration.minutes(5);

/**
 * The resolver in ortresd, whose own services read secrets too: with one cache a vault unlocks
 * once, and a reload or a check reaches every reader.
 */
export const layerProxy = Layer.effect(
  SecretResolverCore.SecretResolver,
  Effect.gen(function* () {
    const ortresd = yield* OrtresdInternal.OrtresdInternal;
    const secretProviders = yield* readSecretProviders;
    // Reads nothing without drivers; its label comes from the settings alone.
    const { label } = yield* SecretResolverCore.make({ drivers: [], secretProviders });
    const unanswered = (cause: Cause.Cause<unknown>) =>
      Cause.hasInterruptsOnly(cause)
        ? Effect.interrupt
        : // The cause is not logged: it can hold the values.
          Effect.logWarning("ortresd did not answer for the secrets");
    return SecretResolverCore.SecretResolver.of({
      label,
      read: Effect.fn("SecretResolver.readInOrtresd")(function* (references, options) {
        if (references.length === 0) return [];
        const providers = yield* secretProviders;
        const values = yield* ortresd["internal.secrets.read"]({
          references,
          fresh: options?.fresh === true,
          secretProviders: OrtresdTables.wireInput(providers),
        }).pipe(
          Effect.timeout(READ_TIMEOUT),
          Effect.catchCause((cause) => Effect.as(unanswered(cause), [])),
        );
        return references.map((_, index) => values[index] ?? undefined);
      }),
      invalidate: Effect.fn("SecretResolver.invalidateInOrtresd")(function* (references) {
        yield* ortresd["internal.secrets.invalidate"]({ references: references ?? null }).pipe(
          Effect.timeout(READ_TIMEOUT),
          Effect.catchCause(unanswered),
        );
      }),
    });
  }),
);

const layerHere = Layer.unwrap(
  Effect.map(readSecretProviders, (secretProviders) =>
    SecretResolverCore.layer({ drivers: BUILT_IN_SECRET_PROVIDER_DRIVER_LIST, secretProviders }),
  ),
);

export const layer = OrtresdInternal.whenOrtresd(
  layerProxy.pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
  layerHere,
).pipe(Layer.orDie);
