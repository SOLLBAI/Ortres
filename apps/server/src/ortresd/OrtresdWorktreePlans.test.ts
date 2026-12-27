import { assert, it } from "@effect/vitest";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as Layer from "effect/Layer";
import * as HostProcess from "@ortres/shared/HostProcess";
import {
  DEFAULT_SERVER_SETTINGS,
  ProjectId,
  TaskFolderError,
  type VcsCreateWorktreeInput,
} from "@ortres/contracts";

import * as ServerConfig from "../config.ts";
import { GitManager } from "../git/GitManager.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TaskFolders from "../workspace/TaskFolders.ts";
import * as OrtresdWorktreePlans from "./OrtresdWorktreePlans.ts";

const taskFolderRoot = "/projects/app/.task";

const handlers = (input: { readonly failPlan?: boolean } = {}) => {
  const asked: Array<VcsCreateWorktreeInput> = [];
  const shared: Array<{ readonly cwd: string; readonly branch: string }> = [];
  const layer = Layer.mergeAll(
    Layer.mock(TaskFolders.TaskFolders)({
      createsForProjectFolder: (request) =>
        input.failPlan
          ? Effect.fail(new TaskFolderError({ operation: "plan", detail: "unreadable" }))
          : Effect.succeed(request.cwd === "/projects/app" && request.newRefName !== undefined),
      isTaskFolderPath: (path) => Effect.succeed(path === taskFolderRoot),
    }),
    Layer.mock(GitManager)({
      worktreeCreationOptions: (request) =>
        Effect.sync(() => {
          asked.push(request);
          return { worktreesDirectory: "~/trees", fastCheckout: true, submodules: "none" };
        }),
      shareBranchBase: (cwd, branch) =>
        Effect.sync(() => {
          shared.push({ cwd, branch });
        }),
    }),
    Layer.succeed(ServerConfig.ServerConfig, {
      worktreesDir: "/base/worktrees",
    } as ServerConfig.ServerConfig["Service"]),
    Layer.mock(ServerSettings.ServerSettingsService)({
      getSettings: Effect.succeed({
        ...DEFAULT_SERVER_SETTINGS,
        worktreesDirectory: "~/trees",
        fastWorktreeCheckout: true,
        projectSettingsOverrides: {
          [ProjectId.make("p")]: { worktreeSubmodules: "none", defaultAutoPull: true },
        },
      }),
    }),
    ManagedPolicy.layerTest(),
  );
  return OrtresdWorktreePlans.makeHandlers.pipe(
    Effect.provide(layer),
    Effect.map((made) => ({ ...made, asked, shared })),
  );
};

it.effect("a worktree that is no task folder's gets the settings createWorktree reads", () =>
  Effect.gen(function* () {
    const { vcsCreateWorktreePlan, asked } = yield* handlers();
    const input = { cwd: "/repo", refName: "main", newRefName: "feature", path: null };
    const plan = vcsCreateWorktreePlan(input).pipe(
      // Read when asked, as the driver reads it for each worktree.
      Effect.provideService(HostProcess.HomeDirectory, "/home/me"),
    );
    assert.deepStrictEqual(yield* plan, {
      worktreesDirectory: "~/trees",
      defaultWorktreesDir: "/base/worktrees",
      home: "/home/me",
      submodules: "none",
      fastCheckout: true,
    });
    assert.deepStrictEqual(asked, [input]);
  }),
);

it.effect("the thread of a pull request's worktree reaches the settings lookup", () =>
  Effect.gen(function* () {
    const { vcsCreateWorktreePlan, asked } = yield* handlers();
    yield* vcsCreateWorktreePlan({
      cwd: "/repo",
      refName: "HEAD",
      path: null,
      threadId: "thread",
    }).pipe(Effect.provideService(HostProcess.HomeDirectory, "/home/me"));
    assert.propertyVal(asked[0], "threadId", "thread");
  }),
);

it.effect("a task folder's worktree, or a failed plan, is left to this server", () =>
  Effect.gen(function* () {
    const { vcsCreateWorktreePlan, asked } = yield* handlers();
    const input = { cwd: "/projects/app", refName: "main", newRefName: "feature", path: null };
    assert.isNull(yield* vcsCreateWorktreePlan(input));
    assert.deepStrictEqual(asked, []);
    const failing = yield* handlers({ failPlan: true });
    assert.isTrue(Exit.isFailure(yield* Effect.exit(failing.vcsCreateWorktreePlan(input))));
    const malformed = yield* Effect.exit(vcsCreateWorktreePlan({ cwd: "/repo" }));
    assert.isTrue(Exit.isFailure(malformed));
  }),
);

it.effect("a removal says whether the path is a task folder", () =>
  Effect.gen(function* () {
    const { vcsRemoveWorktreePlan } = yield* handlers();
    assert.deepStrictEqual(yield* vcsRemoveWorktreePlan({ path: taskFolderRoot }), {
      taskFolder: true,
    });
    assert.deepStrictEqual(yield* vcsRemoveWorktreePlan({ path: "/trees/x" }), {
      taskFolder: false,
    });
  }),
);

it.effect("a new branch cut from a base has its base shared, as createWorktree does", () =>
  Effect.gen(function* () {
    const { vcsShareBranchBase, shared } = yield* handlers();
    assert.isNull(yield* vcsShareBranchBase({ cwd: "/repo", branch: "feature" }));
    assert.deepStrictEqual(shared, [{ cwd: "/repo", branch: "feature" }]);
    assert.isTrue(Exit.isFailure(yield* Effect.exit(vcsShareBranchBase({ cwd: "/repo" }))));
  }),
);

it.effect("ortresd's task folders get the settings they read, and no other", () =>
  Effect.gen(function* () {
    const { taskFolderContext } = yield* handlers();
    const context = yield* taskFolderContext().pipe(
      Effect.provideService(HostProcess.HomeDirectory, "/home/me"),
    );
    const { worktreeSubmodules, ...settings } = context.settings as Record<string, unknown>;
    assert.strictEqual(worktreeSubmodules, DEFAULT_SERVER_SETTINGS.worktreeSubmodules);
    assert.deepStrictEqual(settings, {
      newWorktreesStartFromOrigin: DEFAULT_SERVER_SETTINGS.newWorktreesStartFromOrigin,
      worktreesDirectory: "~/trees",
      fastWorktreeCheckout: true,
      projectSettingsOverrides: { p: { worktreeSubmodules: "none" } },
    });
    assert.deepStrictEqual(
      { ...context, settings: null },
      {
        settings: null,
        worktreesDir: "/base/worktrees",
        home: "/home/me",
        layoutCommandsOffBy: null,
        fullAccessOff: null,
      },
    );
  }),
);
