import { DesktopUpdateChannelSchema } from "@ortres/contracts";
import { CLI_RELEASE_BASE_URL_ENV } from "@ortres/shared/cliRelease";
import * as HostProcess from "@ortres/shared/HostProcess";
import * as Config from "effect/Config";
import * as Effect from "effect/Effect";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";

import packageJson from "../../package.json" with { type: "json" };
import { withPinnedRuntimeInstallLock } from "../cloud/pinnedRuntime.ts";
import * as ServiceLauncherClient from "../cloud/serviceLauncherClient.ts";
import * as ServerConfig from "../config.ts";
import * as ManagedPolicy from "../policy/ManagedPolicy.ts";
import * as DesktopHostChannel from "../resourceMonitor/DesktopHostChannel.ts";
import * as OrtresdWriteLeases from "./OrtresdWriteLeases.ts";

const decodeLauncherRequest = Schema.decodeUnknownEffect(
  Schema.Struct({ targetVersion: Schema.String, dbPath: Schema.String }),
);
const decodeDesktopControl = Schema.decodeUnknownEffect(
  Schema.Struct({
    operation: Schema.Literals(["request", "commit", "cancel"]),
    requestId: Schema.String,
    trackSwitch: Schema.optionalKey(
      Schema.Struct({ channel: DesktopUpdateChannelSchema, targetVersion: Schema.String }),
    ),
  }),
);
const decodeLeaseId = Schema.decodeUnknownEffect(OrtresdWriteLeases.LeaseIdInput);
const encodeDefect = Schema.encodeEffect(Schema.Defect());
const encodeCause = (error: unknown) => encodeDefect(error).pipe(Effect.orDie);

/**
 * For the updates ortresd does (node_self_update.rs). This server's process has the channels to
 * the service launcher and the desktop app; what they say goes back as it came. An install hold
 * keeps the prune of old runtimes away from the one ortresd installs.
 */
export const makeHandlers = Effect.gen(function* () {
  const config = yield* ServerConfig.ServerConfig;
  const policy = yield* ManagedPolicy.ManagedPolicy;
  const launcher = yield* ServiceLauncherClient.ServiceLauncherClient;
  const desktop = yield* DesktopHostChannel.DesktopHostChannel;
  const platform = yield* HostProcess.Platform;
  const arch = yield* HostProcess.Architecture;
  const executablePath = yield* HostProcess.ExecutablePath;
  const releaseBaseUrl = yield* Config.String(CLI_RELEASE_BASE_URL_ENV).pipe(Config.option);
  const holds = yield* OrtresdWriteLeases.make({
    resolveRepository: () => Effect.void,
    withFileLock: (_files, effect) => effect,
    withSharedConfigLock: (_key, effect) => effect,
    withWorkspaceLease: (_key, effect) => effect,
    withCheckoutLease: (_key, effect) => withPinnedRuntimeInstallLock(effect),
    invalidateRefs: () => Effect.void,
    claimStatusFetch: () => Effect.void,
  });
  return {
    selfUpdateFacts: () =>
      Effect.succeed({
        version: packageJson.version,
        platform,
        arch,
        executablePath,
        mode: config.mode,
        baseDir: config.baseDir,
        dbPath: config.dbPath,
        desktopHostControlFd: config.desktopHostControlFd ?? null,
        launcherProtocol: launcher.protocol ?? null,
        releaseBaseUrl: Option.getOrNull(releaseBaseUrl),
        policy: policy.document ?? null,
      }),
    selfUpdateRequestLauncher: (payload: unknown) =>
      decodeLauncherRequest(payload).pipe(
        Effect.orDie,
        Effect.flatMap((request) =>
          // ortresd may stop waiting, but the launcher has the request by then.
          launcher.requestUpdate(request).pipe(
            Effect.map((updateId) => ({ updateId })),
            Effect.catchTags({
              ServiceLauncherRejectedError: (error) =>
                Effect.map(encodeCause(error), (cause) => ({ reason: error.reason, cause })),
              ServiceLauncherClientError: (error) =>
                Effect.map(encodeCause(error), (cause) => ({ cause })),
            }),
          ),
        ),
      ),
    selfUpdateDesktopControl: (payload: unknown) =>
      decodeDesktopControl(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ operation, requestId, trackSwitch }) =>
          (operation === "request"
            ? desktop.requestDesktopUpdate(requestId, trackSwitch)
            : operation === "commit"
              ? desktop.commitDesktopUpdate(requestId)
              : desktop.cancelDesktopUpdate(requestId)
          ).pipe(
            Effect.as({}),
            Effect.catch((error) => Effect.map(encodeCause(error), (cause) => ({ cause }))),
          ),
        ),
      ),
    selfUpdateInstallHold: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) =>
          holds.acquire({ leaseId, cwd: config.baseDir, lock: "checkout" }),
        ),
      ),
    selfUpdateInstallHoldRenew: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => holds.renew(leaseId)),
      ),
    selfUpdateInstallHoldRelease: (payload: unknown) =>
      decodeLeaseId(payload).pipe(
        Effect.orDie,
        Effect.flatMap(({ leaseId }) => holds.release(leaseId)),
      ),
  };
});
