import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";

import * as OrtresdCheckoutGuard from "./OrtresdCheckoutGuard.ts";

it.effect("a check dies until one is registered, so ortresd hands the switch back", () =>
  Effect.gen(function* () {
    const guard = yield* OrtresdCheckoutGuard.OrtresdCheckoutGuard;
    const before = yield* Effect.exit(guard.isIdle("GitWorkflowService.switchRef", "/repo"));
    assert.isTrue(Exit.isFailure(before));
    const asked: Array<[string, string]> = [];
    yield* guard.register((operation, cwd) =>
      Effect.sync(() => {
        asked.push([operation, cwd]);
        return cwd !== "/busy";
      }),
    );
    assert.isTrue(yield* guard.isIdle("GitWorkflowService.switchRef", "/repo"));
    assert.isFalse(yield* guard.isIdle("GitWorkflowService.createRef", "/busy"));
    assert.deepStrictEqual(asked, [
      ["GitWorkflowService.switchRef", "/repo"],
      ["GitWorkflowService.createRef", "/busy"],
    ]);
  }).pipe(Effect.provide(OrtresdCheckoutGuard.layer)),
);
