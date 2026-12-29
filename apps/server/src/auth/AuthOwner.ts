import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

/**
 * Which process signs clients in, writes the auth tables, the signing key and the DPoP replay
 * markers, and runs Ortres Connect. "ortresd" only when OrtresdAuth.layerOwner settled it; no other process then may.
 */
export const AuthOwner = Context.Reference<"node" | "ortresd">("ortres/auth/AuthOwner", {
  defaultValue: () => "node",
});

/** `node` as it is, or `ortresd` when ortresd owns sign-in. */
export const layerByOwner = <A, E, R, E2, R2>(
  node: Layer.Layer<A, E, R>,
  ortresd: Layer.Layer<A, E2, R2>,
): Layer.Layer<A, E | E2, R | R2> =>
  Layer.unwrap(
    Effect.map(AuthOwner, (owner): Layer.Layer<A, E | E2, R | R2> =>
      owner === "node" ? node : ortresd,
    ),
  );
