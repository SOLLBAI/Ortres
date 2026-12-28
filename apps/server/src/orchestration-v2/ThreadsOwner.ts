import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

/**
 * Which process writes the orchestration tables and runs the agents. "ortresd" only when
 * OrtresdOrchestration.layerOwner settled it; no other process then may do either.
 */
export const ThreadsOwner = Context.Reference<"node" | "ortresd">(
  "ortres/orchestration-v2/ThreadsOwner",
  { defaultValue: () => "node" },
);

/** `node` as it is, or `ortresd` when ortresd owns the threads. */
export const layerByOwner = <A, E, R, E2, R2>(
  node: Layer.Layer<A, E, R>,
  ortresd: Layer.Layer<A, E2, R2>,
): Layer.Layer<A, E | E2, R | R2> =>
  Layer.unwrap(
    Effect.map(ThreadsOwner, (owner): Layer.Layer<A, E | E2, R | R2> =>
      owner === "node" ? node : ortresd,
    ),
  );
