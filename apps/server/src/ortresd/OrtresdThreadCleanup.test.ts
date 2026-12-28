import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as ResourceCleanupService from "../orchestration-v2/ResourceCleanupService.ts";
import * as OrtresdThreadCleanup from "./OrtresdThreadCleanup.ts";

it.effect("closes one kind of a thread's resources and says when that failed", () => {
  const closed: Array<string> = [];
  const close = (kind: string) => (threadId: string) =>
    Effect.sync(() => {
      closed.push(`${kind} ${threadId}`);
    });
  const layerCleanup = Layer.succeed(ResourceCleanupService.ResourceCleanupService, {
    cleanupScheduledTasks: close("scheduled-tasks"),
    cleanupTerminals: close("terminal"),
    cleanupPreviews: () =>
      Effect.fail(
        new ResourceCleanupService.ResourceCleanupError({
          operation: "preview",
          cause: new Error("still open"),
        }),
      ),
    cleanupDevices: close("device"),
    cleanupAttachments: () => Effect.void,
  });
  return Effect.gen(function* () {
    const { orchestrationCleanup: ask } = yield* OrtresdThreadCleanup.makeHandlers;
    for (const resource of ["scheduled-tasks", "terminal", "device"]) {
      assert.strictEqual(yield* ask({ resource, threadId: "thread-1" }), null);
    }
    assert.deepEqual(closed, ["scheduled-tasks thread-1", "terminal thread-1", "device thread-1"]);
    assert.include(yield* ask({ resource: "preview", threadId: "thread-1" }), "still open");
  }).pipe(
    Effect.provide(
      OrtresdThreadCleanup.layerRegister.pipe(
        Layer.provideMerge(Layer.mergeAll(OrtresdThreadCleanup.layer, layerCleanup)),
      ),
    ),
  );
});
