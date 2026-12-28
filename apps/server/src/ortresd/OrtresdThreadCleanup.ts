import { ThreadId } from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ResourceCleanupService from "../orchestration-v2/ResourceCleanupService.ts";

type Cleanup = (typeof ResourceCleanupService.ResourceCleanupService)["Service"];

/**
 * The services behind the cleanup are built above `layerVcs`, where ortresd's requests are served.
 * `layerVcs` provides this service empty and `layerRegister`, next to the runtime, fills it.
 */
export class OrtresdThreadCleanup extends Context.Service<
  OrtresdThreadCleanup,
  {
    readonly register: (cleanup: Cleanup) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly cleanup: Effect.Effect<Cleanup>;
  }
>()("ortres/ortresd/OrtresdThreadCleanup") {}

export const layer = Layer.sync(OrtresdThreadCleanup, () => {
  let registered: Cleanup | null = null;
  return {
    register: Effect.fn("OrtresdThreadCleanup.register")(function* (cleanup: Cleanup) {
      yield* Effect.sync(() => {
        registered = cleanup;
      });
    }),
    cleanup: Effect.suspend(() =>
      registered === null
        ? Effect.die("The cleanup of threads is not registered yet")
        : Effect.succeed(registered),
    ),
  };
});

/** Needs `ResourceCleanupService.layer`: without it the service does nothing. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const threads = yield* OrtresdThreadCleanup;
    yield* threads.register(yield* ResourceCleanupService.ResourceCleanupService);
  }),
);

const decodeRequest = Schema.decodeUnknownEffect(
  Schema.Struct({
    resource: Schema.Literals(["scheduled-tasks", "terminal", "preview", "device"]),
    threadId: ThreadId,
  }),
);

/** Closes what a thread ortresd deleted leaves behind here. Null once done, else what failed. */
export const makeHandlers = Effect.gen(function* () {
  const threads = yield* OrtresdThreadCleanup;
  return {
    orchestrationCleanup: Effect.fn("OrtresdThreadCleanup.orchestrationCleanup")(function* (
      payload: unknown,
    ) {
      const { resource, threadId } = yield* decodeRequest(payload).pipe(Effect.orDie);
      const cleanup = yield* threads.cleanup;
      const close = {
        "scheduled-tasks": cleanup.cleanupScheduledTasks,
        terminal: cleanup.cleanupTerminals,
        preview: cleanup.cleanupPreviews,
        device: cleanup.cleanupDevices,
      }[resource];
      return yield* close(threadId).pipe(
        Effect.as(null),
        Effect.catch((error) => Effect.succeed(String(error.cause))),
      );
    }),
  };
});
