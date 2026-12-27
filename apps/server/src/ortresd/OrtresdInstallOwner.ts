import * as Effect from "effect/Effect";
import * as Option from "effect/Option";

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
