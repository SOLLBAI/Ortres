import { ProviderSetupError, type ProviderInstanceId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/**
 * Whether ortresd, not this server, installs and cleans up the managed Codex and Antigravity
 * runtimes: ortresd started this server, and no administrator's policy applies (the
 * `managedPolicy` of the listen line, see sidecar.ts).
 */
export const ortresdOwnsInstalls = Effect.gen(function* () {
  const config = yield* OrtresdInternal.OrtresdInternalConfig.pipe(Effect.orDie);
  if (Option.isNone(config)) return false;
  return (yield* ManagedPolicy.ManagedPolicy).summary === undefined;
});

/** ortresd's installer, while it owns the managed runtimes; none while this server does. */
export const OrtresdInstalls = Context.Reference<
  Option.Option<OrtresdInternal.OrtresdInternal["Service"]>
>("ortres/ortresd/OrtresdInstalls", { defaultValue: () => Option.none() });

export const layerOrtresdInstalls = Layer.unwrap(
  Effect.map(ortresdOwnsInstalls, (owns) =>
    owns
      ? Layer.effect(
          OrtresdInstalls,
          Effect.map(OrtresdInternal.OrtresdInternal, Option.some),
        ).pipe(Layer.provide(OrtresdInternal.layerFromConfig))
      : Layer.succeed(OrtresdInstalls, Option.none()),
  ),
);

const isSetupError = Schema.is(ProviderSetupError);

/** A failed call to ortresd, as clients read a refused setup step. */
export const setupError = (instanceId: ProviderInstanceId, operation: string) => (error: unknown) =>
  isSetupError(error)
    ? error
    : new ProviderSetupError({
        instanceId,
        operation,
        detail: "Could not reach the installer. Try again.",
      });

/** ortresd's installation behind one instance, in the shape the updater drives. */
export const installationOf = (
  client: OrtresdInternal.OrtresdInternal["Service"],
  instanceId: ProviderInstanceId,
) => {
  const changes = client["internal.providerInstall.subscribe"]({ instanceId }).pipe(
    Stream.mapError(setupError(instanceId, "observe-install")),
  );
  return {
    start: client["internal.providerInstall.start"]({ instanceId }).pipe(
      Effect.mapError(setupError(instanceId, "install")),
    ),
    changes,
    state: Stream.runHead(changes).pipe(Effect.map(Option.getOrThrow)),
  };
};
