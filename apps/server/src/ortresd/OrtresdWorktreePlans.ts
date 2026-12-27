import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";
import {
  managedRuntimeModeDenial,
  ThreadId,
  VcsCreateWorktreeInput,
  type ServerSettings as ServerSettingsValues,
} from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";

import * as ServerConfig from "../config.ts";
import { GitManager } from "../git/GitManager.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as TaskFolders from "../workspace/TaskFolders.ts";

/**
 * What ortresd asks before it runs `vcs.createWorktree` / `vcs.removeWorktree` itself: whether
 * a task folder takes the request, the settings `GitManager.createWorktree` passes to the
 * driver, and what `TaskFolders` takes from this server. Nothing here writes, except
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

const TASK_FOLDER_SETTINGS = ["newWorktreesStartFromOrigin", "worktreeSubmodules"] as const;

/**
 * The settings ortresd's task folders read (task_folders/live.rs), and no other: others hold secrets.
 */
const taskFolderSettings = (settings: ServerSettingsValues) => {
  const picked = (source: Partial<Record<(typeof TASK_FOLDER_SETTINGS)[number], unknown>>) =>
    Object.fromEntries(
      TASK_FOLDER_SETTINGS.flatMap((key) =>
        source[key] === undefined ? [] : [[key, source[key]]],
      ),
    );
  return {
    ...picked(settings),
    worktreesDirectory: settings.worktreesDirectory,
    fastWorktreeCheckout: settings.fastWorktreeCheckout,
    projectSettingsOverrides: Object.fromEntries(
      Object.entries(settings.projectSettingsOverrides).map(([projectId, overrides]) => [
        projectId,
        picked(overrides),
      ]),
    ),
  };
};

const decodeCreateWorktree = Schema.decodeUnknownEffect(VcsCreateWorktreeInput);
const decodeWorktreeThread = Schema.decodeUnknownEffect(
  Schema.Struct({ threadId: Schema.optionalKey(ThreadId) }),
);
const decodeRemoveWorktree = Schema.decodeUnknownEffect(Schema.Struct({ path: Schema.String }));
const decodeShareBranchBase = Schema.decodeUnknownEffect(
  Schema.Struct({ cwd: Schema.String, branch: Schema.String }),
);

export const makeHandlers = Effect.gen(function* () {
  const taskFolders = yield* TaskFolders.TaskFolders;
  const git = yield* GitManager;
  const config = yield* ServerConfig.ServerConfig;
  const settings = yield* ServerSettings.ServerSettingsService;
  const managedPolicy = yield* ManagedPolicy.ManagedPolicy;
  return {
    /** What `TaskFolders` takes from this server, for a request ortresd runs itself. */
    taskFolderContext: Effect.fn("OrtresdWorktreePlans.taskFolderContext")(function* () {
      return {
        settings: taskFolderSettings(yield* settings.getSettings),
        worktreesDir: config.worktreesDir,
        home: yield* HostProcess.HomeDirectory,
        layoutCommandsOffBy:
          ManagedPolicy.deniedBy(managedPolicy, "worktreeLayoutCommands") ?? null,
        fullAccessOff: managedRuntimeModeDenial(managedPolicy.summary, "full-access") ?? null,
      };
    }, Effect.orDie),
    /** Null when a task folder is made for the request; the settings otherwise. */
    vcsCreateWorktreePlan: Effect.fn("OrtresdWorktreePlans.createWorktree")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeCreateWorktree(payload);
      if (yield* taskFolders.createsForProjectFolder(input)) return null;
      // A pull request's worktree reads the settings of its thread's project.
      const options = yield* git.worktreeCreationOptions({
        ...input,
        ...(yield* decodeWorktreeThread(payload)),
      });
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
