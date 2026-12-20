import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

import { clearCacheDirectories } from "../git/clearCacheDirectories.ts";
import { assertCheckoutIdle } from "../git/sharedCheckoutGuard.ts";
import * as VcsDriverRegistry from "../vcs/VcsDriverRegistry.ts";
import * as GitWorkflowService from "../git/GitWorkflowService.ts";
import * as ThreadManagementService from "../orchestration-v2/ThreadManagementService.ts";
import * as ProjectService from "../project/ProjectService.ts";

/** Whether no thread is working in `cwd`'s checkout, as `assertCheckoutIdle` decides it. */
export type CheckoutIdleCheck = (operation: string, cwd: string) => Effect.Effect<boolean>;

/**
 * `assertCheckoutIdle` needs the runtime's `ThreadManagementService`, built above `layerVcs`.
 * `layerVcs` provides this registry empty and `layerRegister`, next to the runtime, fills it.
 * Until then a check dies, so ortresd hands the switch back.
 */
export class OrtresdCheckoutGuard extends Context.Service<
  OrtresdCheckoutGuard,
  {
    readonly register: (check: CheckoutIdleCheck) => Effect.Effect<void>;
    /** Dies while no check is registered. */
    readonly isIdle: CheckoutIdleCheck;
  }
>()("ortres/ortresd/OrtresdCheckoutGuard") {}

export const layer = Layer.sync(OrtresdCheckoutGuard, () => {
  let registered: CheckoutIdleCheck | null = null;
  return {
    register: Effect.fn("OrtresdCheckoutGuard.register")(function* (check: CheckoutIdleCheck) {
      yield* Effect.sync(() => {
        registered = check;
      });
    }),
    isIdle: Effect.fn("OrtresdCheckoutGuard.isIdle")(function* (operation: string, cwd: string) {
      if (registered === null) return yield* Effect.die("No checkout guard is registered yet");
      return yield* registered(operation, cwd);
    }),
  };
});

/** Registers `assertCheckoutIdle`: a busy checkout answers `false`, and Node then answers the switch. */
export const layerRegister = Layer.effectDiscard(
  Effect.gen(function* () {
    const guard = yield* OrtresdCheckoutGuard;
    const context = yield* Effect.context<
      | GitWorkflowService.GitWorkflowService
      | ProjectService.ProjectService
      | ThreadManagementService.ThreadManagementService
    >();
    yield* guard.register((operation, cwd) =>
      assertCheckoutIdle(operation, cwd).pipe(
        Effect.as(true),
        Effect.catchTags({ GitCommandError: () => Effect.succeed(false) }),
        Effect.provideContext(context),
      ),
    );
  }),
);

const decodeCheckoutIdle = Schema.decodeUnknownEffect(
  Schema.Struct({ operation: Schema.String, cwd: Schema.String }),
);
const decodeCwd = Schema.decodeUnknownEffect(Schema.Struct({ cwd: Schema.String }));

/**
 * For ortresd's ref switches: `vcsCheckoutIdle` (`false` hands the switch back here, which
 * answers with its own error) and `vcsClearCaches`, `createRef`'s `clearCaches`, run inside
 * the checkout lease. Neither writes to git.
 */
export const makeHandlers = Effect.gen(function* () {
  const guard = yield* OrtresdCheckoutGuard;
  const registry = yield* VcsDriverRegistry.VcsDriverRegistry;
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  return {
    vcsCheckoutIdle: (payload: unknown) =>
      decodeCheckoutIdle(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ operation, cwd }) => guard.isIdle(operation, cwd)),
      ),
    // The branch is made either way; a cache that stays only costs disk space.
    vcsClearCaches: (payload: unknown) =>
      decodeCwd(payload).pipe(
        Effect.flatMap(({ cwd }) => registry.resolve({ cwd })),
        Effect.flatMap((handle) => clearCacheDirectories(handle.repository.rootPath)),
        Effect.provideService(FileSystem.FileSystem, fileSystem),
        Effect.provideService(Path.Path, path),
        Effect.tap((removed) =>
          removed.length === 0 ? Effect.void : Effect.logInfo("cleared build caches", { removed }),
        ),
        Effect.ignore,
        Effect.as(null),
      ),
  };
});
