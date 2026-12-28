import { assert, it } from "@effect/vitest";
import { TextGenerationError } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as OrtresdThreadTitles from "./OrtresdThreadTitles.ts";

it.effect("writes a title for ortresd's thread and refreshes its pull requests", () => {
  const refreshed: Array<string> = [];
  const layerServices = Layer.mergeAll(
    OrtresdThreadTitles.layer,
    Layer.mock(TextGeneration.TextGeneration)({
      generateThreadTitle: ({ message }) =>
        message === "fail"
          ? Effect.fail(
              new TextGenerationError({ operation: "generateThreadTitle", detail: "No model" }),
            )
          : Effect.succeed({ title: message }),
    }),
    Layer.mock(PullRequestService.PullRequestService)({
      refreshAfterTurn: (projectId) =>
        Effect.sync(() => {
          refreshed.push(projectId);
        }),
    }),
  );
  return Effect.gen(function* () {
    const handlers = yield* OrtresdThreadTitles.makeHandlers;
    const title = (message: string) =>
      handlers.orchestrationTitle({
        cwd: "/work",
        modelSelection: { instanceId: "replay", model: "multi-turn" },
        projectId: "project-1",
        message,
      });
    const made: unknown = yield* title("Fix login");
    assert.deepEqual(made, { value: { title: "Fix login", needsRefinement: null } });
    const refused: unknown = yield* title("fail");
    assert.deepEqual(refused, { error: { detail: "No model" } });
    yield* handlers.orchestrationTurnEnded({ projectId: "project-1" });
    assert.deepEqual(refreshed, ["project-1"]);
  }).pipe(
    Effect.provide(OrtresdThreadTitles.layerRegister.pipe(Layer.provideMerge(layerServices))),
  );
});
