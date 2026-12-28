import { assert, it } from "@effect/vitest";
import { PullRequestOperationError, SourceControlProviderKind } from "@ortres/contracts";
import { PullRequestProviderError } from "@ortres/source-control-core/server/PullRequestProvider";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";

import { GitManager } from "../git/GitManager.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import * as GitVcsDriver from "../vcs/GitVcsDriver.ts";
import * as VcsProcess from "../vcs/VcsProcess.ts";
import * as OrtresdBackgroundReads from "./OrtresdBackgroundReads.ts";

const reference = { projectId: "project-1", host: "gitlab.com", repository: "o/r", number: 7 };

it.effect("reads a pull request in the background and keeps why a read failed", () => {
  const seen: Array<unknown> = [];
  const layerServices = Layer.mergeAll(
    Layer.mock(PullRequestService.PullRequestService)({
      stack: (_input, options) =>
        Effect.gen(function* () {
          seen.push(options, yield* GitVcsDriver.BackgroundGitWork, yield* VcsProcess.Background);
          return null;
        }),
      detail: (input) =>
        Effect.sync(() => seen.push(input.allowStale)).pipe(
          Effect.andThen(
            Effect.fail(
              new PullRequestOperationError({
                operation: "detail",
                detail: "Wait",
                cause: new PullRequestProviderError({
                  provider: SourceControlProviderKind.make("gitlab"),
                  operation: "getDetail",
                  reason: "rate-limited",
                  detail: "Wait",
                  retryAt: 5,
                }),
              }),
            ),
          ),
        ),
      invalidate: (input, options) =>
        Effect.sync(() => {
          seen.push(input.reference?.number, options);
        }),
    }),
    Layer.mock(GitManager)({
      branchPullRequest: (input, options) =>
        Effect.sync(() => {
          seen.push(input, options);
          return null;
        }),
    }),
  );
  return Effect.gen(function* () {
    const handlers = yield* OrtresdBackgroundReads.makeHandlers;
    const read = (name: string) => handlers.orchestrationPullRequestRead({ read: name, reference });
    assert.deepEqual(yield* read("stack"), { value: null });
    assert.deepEqual(seen.splice(0), [{ includeDetails: false }, true, true]);
    assert.deepEqual(yield* read("detail"), {
      error: {
        _tag: "PullRequestOperationError",
        operation: "detail",
        detail: "Wait",
        message: "Pull request operation detail failed: Wait",
        cause: {
          _tag: "PullRequestProviderError",
          provider: "gitlab",
          operation: "getDetail",
          reason: "rate-limited",
          detail: "Wait",
          retryAt: 5,
          message: "gitlab failed in getDetail: Wait",
        },
      },
    });
    assert.deepEqual(seen.splice(0), [false]);
    yield* handlers.orchestrationPullRequestForget({ reference });
    assert.deepEqual(seen.splice(0), [7, undefined]);
    const options = { refresh: true, freshGitState: false, confirmTerminal: true };
    const branch = { cwd: "/work", branch: "topic" };
    const found: unknown = yield* handlers.orchestrationBranchPullRequest({
      ...branch,
      ...options,
    });
    assert.deepEqual(found, { value: null });
    assert.deepEqual(seen, [branch, options]);
  }).pipe(Effect.provide(layerServices));
});
