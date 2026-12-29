import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

/**
 * Which process signs clients in and writes the auth tables, the signing key and the DPoP replay
 * markers. "ortresd" only when OrtresdAuth.layerOwner settled it; no other process then may.
 */
export const AuthOwner = Context.Reference<"node" | "ortresd">("ortres/auth/AuthOwner", {
  defaultValue: () => "node",
});

/**
 * What signs in or writes for it, built only while this server owns that. It cannot ask ortresd
 * yet, so a server without sign-in of its own ends instead of becoming a second writer.
 */
export const layerOnlyByOwner = <A, E, R>(layer: Layer.Layer<A, E, R>): Layer.Layer<A, E, R> =>
  Layer.unwrap(
    Effect.flatMap(AuthOwner, (owner) =>
      owner === "node"
        ? Effect.succeed(layer)
        : Effect.die("ortresd owns sign-in, and this server cannot ask it yet"),
    ),
  );
