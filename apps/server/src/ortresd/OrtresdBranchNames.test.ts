import { assert, it } from "@effect/vitest";
import { TextGenerationError } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as TextGeneration from "../textGeneration/TextGeneration.ts";
import * as OrtresdThreadTitles from "./OrtresdThreadTitles.ts";

const layerServices = Layer.mergeAll(
  OrtresdThreadTitles.layer,
  Layer.mock(TextGeneration.TextGeneration)({
    generateBranchName: ({ message, naming }) =>
      message === "fail"
        ? Effect.fail(
            new TextGenerationError({ operation: "generateBranchName", detail: "No model" }),
          )
        : Effect.succeed({ branch: `${naming?.prefix}/${message}` }),
  }),
  Layer.mock(PullRequestService.PullRequestService)({}),
);

it.effect("names a branch for a launch that ortresd runs", () =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdThreadTitles.makeHandlers;
    const name = (message: string) =>
      handlers.orchestrationBranchName({
        naming: { mode: "semantic", prefix: "team", instructions: "" },
        cwd: "/work",
        message,
        attachments: [],
        modelSelection: { instanceId: "replay", model: "multi-turn" },
        projectId: "project-1",
      });
    const named: unknown = yield* name("fix-login");
    assert.deepEqual(named, { value: { branch: "team/fix-login" } });
    const refused: unknown = yield* name("fail");
    assert.deepEqual(refused, { error: { detail: "No model" } });
  }).pipe(
    Effect.provide(OrtresdThreadTitles.layerRegister.pipe(Layer.provideMerge(layerServices))),
  ),
);
