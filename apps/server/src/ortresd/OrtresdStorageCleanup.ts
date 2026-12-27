import {
  type GitManagerServiceError,
  ProviderSessionId,
  ServerSettings,
  type ServerSettingsError,
  type StorageCleanupReport,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import type { GitBranchPullRequest } from "../git/GitManager.ts";
import * as OrtresdInternal from "./OrtresdInternal.ts";

/**
 * ortresd runs the storage cleanup sweep when it started this server: it alone deletes worktrees
 * and folders then. This server decides when to sweep and answers from what only it knows.
 */

interface Sweep {
  readonly report: StorageCleanupReport;
  readonly waiting: boolean;
  readonly kept: ReadonlyArray<string>;
}

interface Questions {
  readonly settings: Effect.Effect<ServerSettings, ServerSettingsError>;
  readonly paths: Effect.Effect<Record<string, string>>;
  readonly isLive: (providerSessionId: ProviderSessionId) => Effect.Effect<boolean>;
  readonly pullRequest: (input: {
    readonly cwd: string;
    readonly branch: string;
  }) => Effect.Effect<GitBranchPullRequest | null, GitManagerServiceError>;
  readonly reconcileBranch: (input: {
    readonly cwd: string;
    readonly refName: string | null;
  }) => Effect.Effect<void>;
  readonly threadRecords: Effect.Effect<void>;
}

/** `StorageCleanup` sits above `layerVcs`, where ortresd's requests are served: it registers. */
export class OrtresdStorageCleanup extends Context.Service<
  OrtresdStorageCleanup,
  {
    /** `None` when ortresd did not start this server. Dies when ortresd does not answer. */
    readonly sweep: Option.Option<
      (trigger: StorageCleanupReport["trigger"]) => Effect.Effect<Sweep>
    >;
    readonly register: (questions: Questions) => Effect.Effect<void>;
    /** Dies while nothing is registered. */
    readonly questions: Effect.Effect<Questions>;
  }
>()("ortres/ortresd/OrtresdStorageCleanup") {}

export const make = (sweep: OrtresdStorageCleanup["Service"]["sweep"]) => {
  let registered: Questions | null = null;
  return OrtresdStorageCleanup.of({
    sweep,
    register: Effect.fn("OrtresdStorageCleanup.register")((questions: Questions) =>
      Effect.sync(() => {
        registered = questions;
      }),
    ),
    questions: Effect.suspend(() =>
      registered === null
        ? Effect.die("The storage cleanup questions are not registered yet")
        : Effect.succeed(registered),
    ),
  });
};

export const layer = Layer.unwrap(
  Effect.map(
    OrtresdInternal.OrtresdInternalConfig,
    Option.match({
      onNone: () => Layer.sync(OrtresdStorageCleanup, () => make(Option.none())),
      onSome: () =>
        Layer.effect(
          OrtresdStorageCleanup,
          Effect.map(OrtresdInternal.OrtresdInternal, (ortresd) =>
            make(
              Option.some((trigger) =>
                ortresd["internal.storageCleanup.sweep"]({ trigger }).pipe(Effect.orDie),
              ),
            ),
          ),
        ).pipe(Layer.provide(OrtresdInternal.layerFromConfig)),
    }),
  ),
);

// Never the whole settings: they hold secrets.
const CleanupSettings = Schema.Struct({
  storageCleanup: ServerSettings.fields.storageCleanup,
  worktreeCleanup: ServerSettings.fields.worktreeCleanup,
  projectSettingsOverrides: ServerSettings.fields.projectSettingsOverrides,
  autoResumeLimitedThreads: ServerSettings.fields.autoResumeLimitedThreads,
  snoozeLimitedThreads: ServerSettings.fields.snoozeLimitedThreads,
  worktreesDirectory: ServerSettings.fields.worktreesDirectory,
  previousWorktreesDirectories: ServerSettings.fields.previousWorktreesDirectories,
});
const encodeSettings = Schema.encodeEffect(CleanupSettings);
const decodeIsLive = Schema.decodeUnknownEffect(
  Schema.Struct({ providerSessionId: ProviderSessionId }),
);
const decodePullRequest = Schema.decodeUnknownEffect(
  Schema.Struct({ cwd: Schema.String, branch: Schema.String }),
);
const decodeReconcile = Schema.decodeUnknownEffect(
  Schema.Struct({ cwd: Schema.String, refName: Schema.NullOr(Schema.String) }),
);

export const makeHandlers = Effect.gen(function* () {
  const cleanup = yield* OrtresdStorageCleanup;
  return {
    storageCleanupSettings: Effect.fn("OrtresdStorageCleanup.settings")(function* () {
      const settings = yield* (yield* cleanup.questions).settings.pipe(Effect.orDie);
      return yield* encodeSettings({
        ...settings,
        projectSettingsOverrides: Object.fromEntries(
          Object.entries(settings.projectSettingsOverrides).map(
            ([projectId, { worktreeCleanup }]) => [
              projectId,
              worktreeCleanup === undefined ? {} : { worktreeCleanup },
            ],
          ),
        ),
      }).pipe(Effect.orDie);
    }),
    storageCleanupPaths: Effect.fn("OrtresdStorageCleanup.paths")(function* () {
      return yield* (yield* cleanup.questions).paths;
    }),
    storageCleanupIsLive: Effect.fn("OrtresdStorageCleanup.isLive")(function* (payload: unknown) {
      const { providerSessionId } = yield* decodeIsLive(payload).pipe(Effect.orDie);
      return yield* (yield* cleanup.questions).isLive(providerSessionId);
    }),
    // A failed lookup fails the request: `null` would say there is no pull request.
    storageCleanupPullRequest: Effect.fn("OrtresdStorageCleanup.pullRequest")(function* (
      payload: unknown,
    ) {
      const input = yield* decodePullRequest(payload).pipe(Effect.orDie);
      const found = yield* (yield* cleanup.questions).pullRequest(input).pipe(Effect.orDie);
      return found === null
        ? null
        : {
            state: found.state,
            headRef: found.headRef,
            baseRef: found.baseRef,
            headSha: found.headSha ?? null,
          };
    }),
    storageCleanupReconcileBranch: Effect.fn("OrtresdStorageCleanup.reconcileBranch")(function* (
      payload: unknown,
    ) {
      const input = yield* decodeReconcile(payload).pipe(Effect.orDie);
      yield* (yield* cleanup.questions).reconcileBranch(input);
      return null;
    }),
    storageCleanupThreadRecords: Effect.fn("OrtresdStorageCleanup.threadRecords")(function* () {
      yield* (yield* cleanup.questions).threadRecords;
      return null;
    }),
  };
});
