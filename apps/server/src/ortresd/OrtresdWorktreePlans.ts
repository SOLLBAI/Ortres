import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import { VcsCreateWorktreeInput } from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";

import * as ServerConfig from "../config.ts";
import { GitManager } from "../git/GitManager.ts";
import * as TaskFolders from "../workspace/TaskFolders.ts";

/**
 * What ortresd asks before it runs `vcs.createWorktree` / `vcs.removeWorktree` itself: whether
 * a task folder (made and removed only here) takes the request, and the settings
 * `GitManager.createWorktree` passes to the driver. Nothing here writes, except
 * `vcsShareBranchBase`, which runs after ortresd's write as `GitManager.createWorktree` does.
 */
export interface CreateWorktreePlan {
  readonly worktreesDirectory: string;
  /** `ServerConfig.worktreesDir`, the folder an empty `worktreesDirectory` means. */
  readonly defaultWorktreesDir: string;
  readonly home: string;
  readonly submodules: string | null;
  readonly fastCheckout: boolean;
}

const decodeCreateWorktree = Schema.decodeUnknownEffect(VcsCreateWorktreeInput);
const decodeRemoveWorktree = Schema.decodeUnknownEffect(Schema.Struct({ path: Schema.String }));
const decodeShareBranchBase = Schema.decodeUnknownEffect(
  Schema.Struct({ cwd: Schema.String, branch: Schema.String }),
);

export const makeHandlers = Effect.gen(function* () {
  const taskFolders = yield* TaskFolders.TaskFolders;
  const git = yield* GitManager;
  const config = yield* ServerConfig.ServerConfig;
  return {
    /** Null when a task folder is made for the request; the settings otherwise. */
    vcsCreateWorktreePlan: Effect.fn("OrtresdWorktreePlans.createWorktree")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeCreateWorktree(payload);
      if (yield* taskFolders.createsForProjectFolder(input)) return null;
      const options = yield* git.worktreeCreationOptions(input);
      return {
        worktreesDirectory: options.worktreesDirectory,
        defaultWorktreesDir: config.worktreesDir,
        home: yield* HostProcess.HomeDirectory,
        submodules: options.submodules,
        fastCheckout: options.fastCheckout === true,
      } satisfies CreateWorktreePlan;
    }, Effect.orDie),
    /** Whether `path` is a task folder, which `removeIfTaskFolder` removes. */
    vcsRemoveWorktreePlan: Effect.fn("OrtresdWorktreePlans.removeWorktree")(function* (
      payload: unknown,
    ) {
      const { path } = yield* decodeRemoveWorktree(payload);
      return { taskFolder: yield* taskFolders.isTaskFolderPath(path) };
    }, Effect.orDie),
    /**
     * After ortresd made a worktree with `newRefName` and `baseRefName`: what
     * `GitManager.createWorktree` runs once the driver is done (`shareBranchBase`).
     */
    vcsShareBranchBase: Effect.fn("OrtresdWorktreePlans.shareBranchBase")(function* (
      payload: unknown,
    ) {
      const { cwd, branch } = yield* decodeShareBranchBase(payload);
      yield* git.shareBranchBase(cwd, branch);
      return null;
    }, Effect.orDie),
  };
});
