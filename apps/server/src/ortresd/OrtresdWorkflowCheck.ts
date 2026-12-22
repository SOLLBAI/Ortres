import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Schema from "effect/Schema";

import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import { workflowWriteRefusal } from "../team/teamLiveWork.ts";

/** Why `next` may not replace the `stored` team document, or null: `workflowWriteRefusal`. */
export type WorkflowCheck = (stored: string, next: string) => Effect.Effect<string | null>;

/**
 * `workflowWriteRefusal` needs the runtime's `ThreadManagementService`, built above `layerVcs`.
 * `layerVcs` provides this registry empty and `layerRegister`, next to the runtime, fills it.
 * Until then a check dies, so ortresd refuses the save it would have judged.
 */
export class OrtresdWorkflowCheck extends Context.Service<
  OrtresdWorkflowCheck,
  {
    readonly register: (check: WorkflowCheck) => Effect.Effect<void>;
    /** Dies while no check is registered. */
    readonly refusal: WorkflowCheck;
  }
>()("ortres/ortresd/OrtresdWorkflowCheck") {}

export const layer = Layer.sync(OrtresdWorkflowCheck, () => {
  let registered: WorkflowCheck | null = null;
  return {
    register: Effect.fn("OrtresdWorkflowCheck.register")(function* (check: WorkflowCheck) {
      yield* Effect.sync(() => {
        registered = check;
      });
    }),
    refusal: Effect.fn("OrtresdWorkflowCheck.refusal")(function* (stored: string, next: string) {
      if (registered === null) return yield* Effect.die("No workflow check is registered yet");
      return yield* registered(stored, next);
    }),
  };
});

/** Registers `workflowWriteRefusal` over the runtime's threads, as ws.ts runs it. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const checks = yield* OrtresdWorkflowCheck;
    const threads = yield* ThreadManagementService.ThreadManagementService;
    yield* checks.register((stored, next) =>
      workflowWriteRefusal(stored, next).pipe(
        Effect.provideService(ThreadManagementService.ThreadManagementService, threads),
      ),
    );
  }),
);

const decodeInput = Schema.decodeUnknownEffect(
  Schema.Struct({ stored: Schema.String, next: Schema.String }),
);

/** `teamWorkflowWriteRefusal`, for the team saves ortresd writes. */
export const makeHandlers = Effect.gen(function* () {
  const checks = yield* OrtresdWorkflowCheck;
  return {
    teamWorkflowWriteRefusal: (payload: unknown) =>
      decodeInput(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ stored, next }) => checks.refusal(stored, next)),
      ),
  };
});
