import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import { ProjectId, ThreadId } from "@ortres/contracts";

import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectService from "../project/ProjectService.ts";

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

it.effect("the registered check is assertCheckoutIdle: a busy checkout answers false", () => {
  const projectId = ProjectId.make("project-a");
  const services = Layer.mergeAll(
    Layer.mock(GitWorkflowService.GitWorkflowService)({
      repositoryRoot: (cwd) => Effect.succeed(cwd),
    }),
    Layer.mock(ProjectService.ProjectService)({
      snapshot: Effect.succeed({
        projects: [
          { id: projectId, workspaceRoot: "/busy" },
          { id: ProjectId.make("project-b"), workspaceRoot: "/idle" },
        ],
      } as never),
    }),
    Layer.mock(ThreadManagementService.ThreadManagementService)({
      getShellSnapshot: (options) =>
        Effect.succeed({
          threads:
            options?.projectId === projectId
              ? [
                  {
                    id: ThreadId.make("working"),
                    title: "working",
                    projectId,
                    worktreePath: null,
                    activityRunStatus: "running",
                  },
                ]
              : [],
          archivedThreads: [],
        } as never),
    }),
  );
  return Effect.gen(function* () {
    const guard = yield* OrtresdCheckoutGuard.OrtresdCheckoutGuard;
    assert.isFalse(yield* guard.isIdle("GitWorkflowService.switchRef", "/busy"));
    assert.isTrue(yield* guard.isIdle("GitWorkflowService.switchRef", "/idle"));
  }).pipe(
    Effect.provide(
      OrtresdCheckoutGuard.layerRegister.pipe(
        Layer.provideMerge(OrtresdCheckoutGuard.layer),
        Layer.provide(services),
      ),
    ),
  );
});
