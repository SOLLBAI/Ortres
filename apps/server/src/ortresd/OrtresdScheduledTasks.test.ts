import { assert, it } from "@effect/vitest";
import { ScheduledTaskId } from "@ortres/contracts";
import * as Deferred from "effect/Deferred";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import { RpcTest } from "effect/rpc";

import * as ThreadLaunchService from "../orchestration-v2/ThreadLaunchService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ManagedProjectFolders from "../project/ManagedProjectFolders.ts";
import * as ScheduledTaskService from "../scheduledTasks/ScheduledTaskService.ts";
import * as SecretRequests from "../secrets/SecretRequests.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";
import * as OrtresdInternalTestkit from "./OrtresdInternalTestkit.ts";
import * as OrtresdScheduledTasks from "./OrtresdScheduledTasks.ts";

const id = ScheduledTaskId.make("scheduled-task:one");

/** Which side deleted, and whether the local recovery and scheduler started. */
const run = Effect.fn("run")(function* (ortresdOwns: boolean) {
  const calls: Array<string> = [];
  const decided = yield* Deferred.make<void>();
  const local = Layer.effect(
    ScheduledTaskService.ScheduledTaskService,
    Effect.gen(function* () {
      const background = yield* ScheduledTaskService.ScheduledTaskBackground;
      yield* background(
        Effect.sync(() => calls.push("background here")).pipe(
          Effect.andThen(Deferred.succeed(decided, undefined)),
        ),
      );
      return ScheduledTaskService.ScheduledTaskService.of({
        delete: (input) =>
          Effect.sync(() => {
            calls.push("delete here");
            return { id: input.id };
          }),
      } as ScheduledTaskService.ScheduledTaskService["Service"]);
    }),
  );
  const client = yield* RpcTest.makeClient(OrtresdInternal.OrtresdInternalRpcs, {
    disableFatalDefects: true,
  }).pipe(
    Effect.provide(
      OrtresdInternal.OrtresdInternalRpcs.toLayer({
        ...OrtresdInternalTestkit.tableDeferrals,
        "internal.scheduledTasks.activate": () =>
          ortresdOwns ? Effect.succeed(null) : Effect.die({ _tag: "OrtresdDefer" }),
        "internal.scheduledTasks.delete": (input) =>
          Effect.sync(() => {
            calls.push("delete in ortresd");
            return { id: input.id };
          }),
      } as never),
    ),
  );
  yield* Effect.gen(function* () {
    const tasks = yield* ScheduledTaskService.ScheduledTaskService;
    yield* tasks.delete({ id });
    if (!ortresdOwns) yield* Deferred.await(decided);
  }).pipe(
    Effect.provide(
      OrtresdScheduledTasks.layerOver(local).pipe(
        Layer.provide(
          Layer.mergeAll(
            Layer.succeed(OrtresdInternal.OrtresdInternal, client),
            Layer.mock(ThreadLaunchService.ThreadLaunchService)({}),
            Layer.mock(ThreadManagementService.ThreadManagementService)({}),
            Layer.mock(ManagedProjectFolders.ManagedProjectFolders)({}),
            Layer.mock(SecretRequests.SecretRequests)({}),
            ManagedPolicy.layerTest(),
          ),
        ),
      ),
    ),
  );
  return calls;
});

it.effect("leaves scheduling and writing to ortresd once it takes over", () =>
  Effect.gen(function* () {
    assert.deepEqual(yield* run(true), ["delete in ortresd"]);
  }),
);

it.effect("schedules and writes here when ortresd defers", () =>
  Effect.gen(function* () {
    assert.deepEqual((yield* run(false)).toSorted(), ["background here", "delete here"]);
  }),
);
