import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";

import * as WorkspaceEntries from "../workspace/WorkspaceEntries.ts";
import * as OrtresdWorkspaceEntries from "./OrtresdWorkspaceEntries.ts";

it.effect("refreshes the entries of the workspace ortresd names", () => {
  const refreshed: Array<string> = [];
  return Effect.gen(function* () {
    const { refreshWorkspaceEntries } = yield* OrtresdWorkspaceEntries.makeHandlers;
    assert.isNull(yield* refreshWorkspaceEntries({ cwd: "/repo" }));
    assert.isTrue(Exit.isFailure(yield* Effect.exit(refreshWorkspaceEntries({}))));
    assert.deepStrictEqual(refreshed, ["/repo"]);
  }).pipe(
    Effect.provide(
      Layer.mock(WorkspaceEntries.WorkspaceEntries)({
        refresh: (cwd) => Effect.sync(() => void refreshed.push(cwd)),
      }),
    ),
  );
});
