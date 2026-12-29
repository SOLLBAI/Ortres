import { assert, it } from "@effect/vitest";
import { GitManagerError, TextGenerationError } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import * as GitManager from "../git/GitManager.ts";
import * as OrtresdStackedActions from "./OrtresdStackedActions.ts";

const request = { cwd: "/a", baseBranch: "main", baseRef: "main", headBranch: "topic" };

const answer = (writePullRequest: GitManager.GitManager["Service"]["writePullRequest"]) =>
  Effect.gen(function* () {
    const handlers = yield* OrtresdStackedActions.makeHandlers;
    return yield* handlers.stackedActionPullRequestText(request);
  }).pipe(Effect.provide(Layer.mock(GitManager.GitManager)({ writePullRequest })));

it.effect("answers with the text or with the encoded failure", () =>
  Effect.gen(function* () {
    assert.deepEqual(
      yield* answer((input) => Effect.succeed({ title: input.headBranch, body: "Body" })),
      { value: { title: "topic", body: "Body" } },
    );
    const failure = new GitManagerError({ operation: "runPrStep", cwd: "/a", detail: "No." });
    assert.deepEqual(yield* answer(() => Effect.fail(failure)), {
      error: { _tag: "GitManagerError", operation: "runPrStep", cwd: "/a", detail: "No." },
      message: "Git manager failed in runPrStep: No.",
    });
  }),
);

it.effect("has a model write the commit message", () =>
  Effect.gen(function* () {
    const asked: unknown[] = [];
    const request = {
      cwd: "/a",
      projectId: "project",
      branch: null,
      includeBranch: true,
      stagedSummary: "A\ta.txt",
      stagedPatch: "patch",
    };
    const answer = (writeCommitMessage: GitManager.GitManager["Service"]["writeCommitMessage"]) =>
      Effect.gen(function* () {
        const handlers = yield* OrtresdStackedActions.makeHandlers;
        return yield* handlers.stackedActionCommitText(request);
      }).pipe(Effect.provide(Layer.mock(GitManager.GitManager)({ writeCommitMessage })));
    const written = { subject: "Add a", body: "", branch: "add-a" };
    assert.deepEqual(
      yield* answer((input) => {
        asked.push(input);
        return Effect.succeed(written);
      }),
      { value: written },
    );
    assert.deepEqual(asked, [request]);
    const failure = new TextGenerationError({ operation: "generateCommitMessage", detail: "No." });
    assert.deepEqual(yield* answer(() => Effect.fail(failure)), {
      error: { _tag: "TextGenerationError", operation: "generateCommitMessage", detail: "No." },
      message: "Text generation failed in generateCommitMessage: No.",
    });
  }),
);
