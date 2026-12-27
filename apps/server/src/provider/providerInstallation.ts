import {
  AntigravitySettings,
  CodexSettings,
  ProviderDriverKind,
  type ProviderInstallCancelInput,
  type ProviderInstallState,
  type ProviderInstanceId,
  ProviderSetupError,
  type ProviderSetupInput,
} from "@ortres/contracts";
import { resolveCommandPath } from "@ortres/shared/shell";
import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import * as Stream from "effect/Stream";

import * as CodexInstallation from "./CodexInstallation.ts";
import * as ServerSettings from "../serverSettings.ts";
import * as AntigravityInstallation from "./AntigravityInstallation.ts";
import { deriveProviderInstanceConfigMap } from "./ProviderInstanceRegistryHydration.ts";
import * as OrtresdInstallOwner from "../ortresd/OrtresdInstallOwner.ts";
import * as ProviderInstanceRegistry from "./ProviderInstanceRegistry.ts";
import * as ProviderRegistry from "./ProviderRegistry.ts";
import { mergeProviderInstanceEnvironment } from "@ortres/provider-core/server/instanceEnvironment";

const ANTIGRAVITY = ProviderDriverKind.make("antigravity");
const hasBinaryPath = Schema.is(Schema.Struct({ binaryPath: Schema.String }));
const decodeCodexSettings = Schema.decodeUnknownEffect(CodexSettings);
const decodeAntigravitySettings = Schema.decodeUnknownEffect(AntigravitySettings);

export interface ProviderInstallPlan {
  readonly driver: ProviderDriverKind;
  /** Executables a removal must not delete; only filled for `remove-install`. */
  readonly protectedPaths: ReadonlyArray<string>;
  readonly updateChecks: boolean;
}

export class ProviderInstallation extends Context.Service<
  ProviderInstallation,
  {
    readonly start: (
      input: ProviderSetupInput,
    ) => Effect.Effect<ProviderInstallState, ProviderSetupError>;
    readonly cancel: (
      input: ProviderInstallCancelInput,
    ) => Effect.Effect<ProviderInstallState, ProviderSetupError>;
    readonly subscribe: (
      input: ProviderSetupInput,
    ) => Stream.Stream<ProviderInstallState, ProviderSetupError>;
    readonly remove: (
      input: ProviderSetupInput,
    ) => Effect.Effect<ProviderInstallState, ProviderSetupError>;
    /** The checks of one install method, for ortresd, which runs the method itself. */
    readonly plan: (
      instanceId: ProviderInstanceId,
      operation: "install" | "cancel-install" | "observe-install" | "remove-install",
    ) => Effect.Effect<ProviderInstallPlan, ProviderSetupError>;
    /** Takes up a change ortresd made to the managed runtime on disk. */
    readonly changed: (
      driver: ProviderDriverKind,
      installed: boolean,
    ) => Effect.Effect<void, ProviderSetupError>;
  }
>()("ortres/provider/providerInstallation") {}

const make = Effect.fn("makeProviderInstallation")(function* () {
  const antigravityInstallation = yield* AntigravityInstallation.AntigravityInstallation;
  const codexInstallation = yield* CodexInstallation.CodexInstallation;
  const instances = yield* ProviderInstanceRegistry.ProviderInstanceRegistry;
  const providers = yield* ProviderRegistry.ProviderRegistry;
  const settings = yield* ServerSettings.ServerSettingsService;
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const scope = yield* Effect.scope;
  // A start during a running install joins it, so one operation is checked once whichever instance asked.
  let accountCheckOperation: string | undefined;

  const readEntries = Effect.fn("ProviderInstallation.readEntries")(function* (
    instanceId: ProviderInstanceId,
    operation: string,
  ) {
    const current = yield* settings.getSettings.pipe(
      Effect.mapError(
        () =>
          new ProviderSetupError({
            instanceId,
            operation,
            detail: "Could not read provider installation settings.",
          }),
      ),
    );
    return deriveProviderInstanceConfigMap(current);
  });

  const requireInstance = Effect.fn("ProviderInstallation.requireInstance")(function* (
    instanceId: ProviderInstanceId,
    operation: string,
    managedOnly = false,
  ) {
    const instance = yield* instances.getInstance(instanceId);
    const isCodex = instance?.driverKind === ProviderDriverKind.make("codex");
    if (instance?.driverKind !== ANTIGRAVITY && !isCodex) {
      return yield* new ProviderSetupError({
        instanceId,
        operation,
        detail: "Managed installation is not available for this provider instance.",
      });
    }
    const installation = isCodex ? codexInstallation : antigravityInstallation;
    const entries = yield* readEntries(instanceId, operation);
    const invalidConfig = () =>
      new ProviderSetupError({
        instanceId,
        operation,
        detail: "The provider instance configuration is invalid.",
      });
    const config = isCodex
      ? yield* decodeCodexSettings(entries[instanceId]?.config ?? {}).pipe(
          Effect.mapError(invalidConfig),
        )
      : yield* decodeAntigravitySettings(entries[instanceId]?.config ?? {}).pipe(
          Effect.mapError(invalidConfig),
        );
    if (isCodex && (!("setupMode" in config) || config.setupMode !== "managed")) {
      return yield* new ProviderSetupError({
        instanceId,
        operation,
        detail: "Choose managed setup to install Codex in Ortres.",
      });
    }
    if (managedOnly && config.binaryPath && (!isCodex || config.binaryPath !== "codex")) {
      return yield* new ProviderSetupError({
        instanceId,
        operation,
        detail:
          "This instance uses a custom executable. Clear its binary path to manage installation in Ortres.",
      });
    }
    return { installation, driver: instance.driverKind };
  });

  const failure =
    (instanceId: ProviderInstanceId) =>
    (
      error:
        | AntigravityInstallation.AntigravityInstallationError
        | CodexInstallation.CodexInstallationError,
    ) =>
      new ProviderSetupError({ instanceId, operation: error.operation, detail: error.detail });

  // Every instance without a custom executable runs the one managed runtime, so an install
  // replaces the runtime behind all of their model lists, not only the instance that asked.
  const checkManagedRuntimeInstances = Effect.fn(
    "ProviderInstallation.checkManagedRuntimeInstances",
  )(function* (instanceId: ProviderInstanceId) {
    const entries = yield* readEntries(instanceId, "install");
    for (const instance of yield* instances.listInstances) {
      if (instance.driverKind !== ANTIGRAVITY || !instance.enabled || !instance.refreshModels) {
        continue;
      }
      const config = yield* decodeAntigravitySettings(
        entries[instance.instanceId]?.config ?? {},
      ).pipe(Effect.option);
      if (Option.isNone(config) || config.value.binaryPath) continue;
      yield* instance.refreshModels().pipe(Effect.ignore({ log: true }));
      yield* providers.refreshInstance(instance.instanceId);
    }
  });

  const start = Effect.fn("ProviderInstallation.start")(function* (input: ProviderSetupInput) {
    const { installation, driver } = yield* requireInstance(input.instanceId, "install", true);
    const started = yield* installation.start.pipe(Effect.mapError(failure(input.instanceId)));
    if (
      driver === ANTIGRAVITY &&
      started.operationId !== null &&
      accountCheckOperation !== started.operationId
    ) {
      accountCheckOperation = started.operationId;
      // Installation outlives the request and may finish while every client is disconnected.
      yield* installation.changes.pipe(
        Stream.filter(
          (state) =>
            state.operationId !== started.operationId ||
            state.phase === "succeeded" ||
            state.phase === "failed" ||
            state.phase === "cancelled",
        ),
        Stream.runHead,
        Effect.flatMap((result) =>
          Option.isSome(result) &&
          result.value.operationId === started.operationId &&
          result.value.phase === "succeeded"
            ? checkManagedRuntimeInstances(input.instanceId)
            : Effect.void,
        ),
        Effect.ignore({ log: true }),
        Effect.forkIn(scope),
      );
    }
    return started;
  });

  const cancel = Effect.fn("ProviderInstallation.cancel")(function* (
    input: ProviderInstallCancelInput,
  ) {
    const { installation } = yield* requireInstance(input.instanceId, "cancel-install");
    return yield* installation
      .cancel(input.operationId)
      .pipe(Effect.mapError(failure(input.instanceId)));
  });

  // Watching an installation is when its owner can act on an update, so the
  // lookup runs then, in the background, unless update checks are off.
  const subscribe = (input: ProviderSetupInput) =>
    Stream.unwrap(
      requireInstance(input.instanceId, "observe-install").pipe(
        Effect.tap(({ installation }) =>
          settings.getSettings.pipe(
            Effect.flatMap((current) =>
              current.enableProviderUpdateChecks
                ? Effect.forkDetach(installation.checkForUpdate)
                : Effect.void,
            ),
            Effect.ignore,
          ),
        ),
        Effect.map(({ installation }) => installation.changes),
      ),
    );

  const protectedBinaryPaths = Effect.fn("ProviderInstallation.protectedBinaryPaths")(function* (
    instanceId: ProviderInstanceId,
  ) {
    const entries = yield* readEntries(instanceId, "remove-install");
    const protectedPaths = yield* Effect.forEach(
      Object.values(entries),
      Effect.fnUntraced(function* (entry) {
        if (!hasBinaryPath(entry.config) || !entry.config.binaryPath.trim()) {
          return [];
        }
        const binaryPath = entry.config.binaryPath.trim();
        const resolved = yield* resolveCommandPath(binaryPath, {
          env: yield* mergeProviderInstanceEnvironment(entry.environment),
        }).pipe(
          Effect.provideService(FileSystem.FileSystem, fileSystem),
          Effect.provideService(Path.Path, path),
        );
        return resolved === null ? [binaryPath] : [binaryPath, resolved];
      }),
    );
    return protectedPaths.flat();
  });

  const refreshDriverInstances = Effect.fn("ProviderInstallation.refreshDriverInstances")(
    function* (driver: ProviderDriverKind) {
      const matching = (yield* instances.listInstances).filter(
        (instance) => instance.driverKind === driver,
      );
      yield* Effect.forEach(
        matching,
        (instance) => providers.refreshInstance(instance.instanceId),
        {
          discard: true,
        },
      );
      return matching;
    },
  );

  const plan = Effect.fn("ProviderInstallation.plan")(function* (
    instanceId: ProviderInstanceId,
    operation: "install" | "cancel-install" | "observe-install" | "remove-install",
  ) {
    const { driver } = yield* requireInstance(
      instanceId,
      operation,
      operation === "install" || operation === "remove-install",
    );
    return {
      driver,
      protectedPaths: operation === "remove-install" ? yield* protectedBinaryPaths(instanceId) : [],
      updateChecks: yield* settings.getSettings.pipe(
        Effect.map((current) => current.enableProviderUpdateChecks),
        Effect.orElseSucceed(() => false),
      ),
    };
  });

  const changed = Effect.fn("ProviderInstallation.changed")(function* (
    driver: ProviderDriverKind,
    installed: boolean,
  ) {
    const [first] = yield* refreshDriverInstances(driver);
    if (installed && driver === ANTIGRAVITY && first !== undefined) {
      yield* checkManagedRuntimeInstances(first.instanceId);
    }
  });

  const remove = Effect.fn("ProviderInstallation.remove")(function* (input: ProviderSetupInput) {
    const { installation, driver } = yield* requireInstance(
      input.instanceId,
      "remove-install",
      true,
    );
    const protectedPaths = yield* protectedBinaryPaths(input.instanceId);
    yield* installation.remove(protectedPaths).pipe(Effect.mapError(failure(input.instanceId)));
    yield* refreshDriverInstances(driver);
    return yield* installation.state;
  });

  const local = { start, cancel, subscribe, remove, plan, changed };
  const ortresd = yield* OrtresdInstallOwner.OrtresdInstalls;
  if (Option.isNone(ortresd)) return local;
  // Two installers would delete each other's files, so every request goes to the one in ortresd,
  // which asks `plan` for the checks above and reports back through `changed`.
  const client = ortresd.value;
  const forward = OrtresdInstallOwner.setupError;
  const forwarded: typeof local = {
    start: (input) =>
      client["internal.providerInstall.start"](input).pipe(
        Effect.mapError(forward(input.instanceId, "install")),
      ),
    cancel: (input) =>
      client["internal.providerInstall.cancel"](input).pipe(
        Effect.mapError(forward(input.instanceId, "cancel-install")),
      ),
    subscribe: (input) =>
      client["internal.providerInstall.subscribe"](input).pipe(
        Stream.mapError(forward(input.instanceId, "observe-install")),
      ),
    remove: (input) =>
      client["internal.providerInstall.remove"](input).pipe(
        Effect.mapError(forward(input.instanceId, "remove-install")),
      ),
    plan,
    changed,
  };
  return forwarded;
});

export const layer = Layer.effect(ProviderInstallation, make());
